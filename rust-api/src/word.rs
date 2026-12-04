use laravel::prelude::*;
use laravel::time::civil::Date;

use crate::auth::require_user;

mod books;
mod check_in;
mod dictionary;
mod learning;
mod quiz;
mod settings;
mod translation;

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        books::routes(route);
        check_in::routes(route);
        settings::routes(route);
        learning::routes(route);
        dictionary::routes(route);
        quiz::routes(route);
        translation::routes(route);
    });
}

fn today() -> laravel::Result<Date> {
    Ok(laravel::now().in_tz("Asia/Shanghai")?.date())
}

fn missing(model: &str, id: i64) -> laravel::Error {
    laravel::abort_with(
        404,
        format!("No query results for model [App\\Models\\Word\\{model}] {id}"),
    )
}
