use laravel::prelude::*;

use crate::auth::require_user;

mod category;
mod item;
mod item_list;
mod item_search;
mod location;
mod relation;
mod tag;

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        location::routes(route);
        category::routes(route);
        tag::routes(route);
        item::routes(route);
        item_list::routes(route);
        item_search::routes(route);
        relation::routes(route);
    });
}

fn missing(model: &str, id: i64) -> laravel::Error {
    laravel::abort_with(
        404,
        format!("No query results for model [App\\Models\\Thing\\{model}] {id}"),
    )
}
