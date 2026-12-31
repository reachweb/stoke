//! Ordered fan-out for the per-entry work of building a content graph.

/// Fewest items worth handing to one more thread.
const MIN_ITEMS_PER_WORKER: usize = 64;

/// Upper bound on threads, so a large machine does not start dozens for one build.
const MAX_WORKERS: usize = 8;

/// Applies `f` to every item and returns the results in input order.
///
/// Splits the work across a few threads once there are enough items to pay for starting them;
/// short lists and single-core machines stay on the calling thread.
pub(crate) fn map_in_parallel<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let workers = (items.len() / MIN_ITEMS_PER_WORKER).min(cores).min(MAX_WORKERS);
    if workers < 2 {
        return items.iter().map(f).collect();
    }

    let f = &f;
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(items.len().div_ceil(workers))
            .map(|chunk| scope.spawn(move || chunk.iter().map(f).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| match handle.join() {
                Ok(results) => results,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_in_parallel_keeps_input_order_at_every_size() {
        for len in [0, 1, 63, 64, 128, 129, 1_000, 2_050] {
            let items: Vec<usize> = (0..len).collect();
            let expected: Vec<usize> = items.iter().map(|n| n * 2).collect();
            assert_eq!(map_in_parallel(&items, |n| n * 2), expected, "{len} items");
        }
    }

    #[test]
    #[should_panic(expected = "item 700")]
    fn map_in_parallel_passes_a_worker_panic_on_to_the_caller() {
        let items: Vec<usize> = (0..1_000).collect();
        map_in_parallel(&items, |n| assert!(*n != 700, "item {n}"));
    }
}
