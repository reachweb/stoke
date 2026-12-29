import { usePage } from '@inertiajs/react';

/**
 * Safely reads Inertia `page.props` when mounted inside an Inertia `<App>`,
 * returning `undefined` when a component is rendered standalone (for example
 * in isolated unit tests without an Inertia provider).
 */
export function useOptionalPageProps<T extends Record<string, unknown>>(): Partial<T> | undefined {
    try {
        return usePage<T>().props;
    } catch {
        return undefined;
    }
}
