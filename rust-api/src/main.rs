use std::process::ExitCode;

use laravel::config::cors::{Allowed, OriginPattern};
use laravel::prelude::*;

mod auth;
mod nav;

fn main() -> ExitCode {
    Application::configure()
        .with_config(|config, env| {
            config.cors.origins = Allowed::only(env.get::<String>("FRONTEND_URL"));
            config.cors.origin_patterns = [
                r"^https://[a-zA-Z0-9.-]+\.dogeow\.com$",
                r"^http://[a-zA-Z0-9.-]+\.local\.test:\d+$",
                r"^http://(localhost|127\.0\.0\.1):\d+$",
                r"^http://100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d+\.\d+:3000$",
            ]
            .into_iter()
            .map(OriginPattern::new)
            .collect();
            config.cors.credentials = true;
        })
        .with_routing(|routing, _| {
            routing.api(nav::routes).health("/up");
        })
        .run()
}
