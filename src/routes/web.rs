use laravel::container::Inject;
use laravel::prelude::*;

use crate::state::AppState;

/// Register web routes (Control Panel, public site delivery, SEO endpoints).
pub fn routes(route: &mut Router) {
    route.get("/", async |state: Inject<AppState>| {
        format!("{} CMS", state.brand_name)
    });
}
