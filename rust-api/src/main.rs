use std::process::ExitCode;

use laravel::config::cors::{Allowed, OriginPattern};
use laravel::config::session::Driver as SessionDriver;
use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

mod ai_translate;
mod api;
mod auth;
mod binary;
mod book;
mod cloud;
mod dashboard;
mod knowledge;
mod media;
mod music;
mod nav;
mod note;
mod notification;
mod outbound;
mod realtime;
mod scheduler;
mod thing;
mod todo;
mod upload;
mod upyun;
mod web_title;
mod word;

fn main() -> ExitCode {
    configure().run()
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_config(|config, env| {
            auth::configure(config, env);
            note::configure(config, env);
            notification::configure(config, env);
            media::configure(config, env);
            cloud::configure(config, env);
            dashboard::configure(config, env);
            music::configure(config, env);
            upload::configure(config, env);
            upyun::configure(config, env);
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
            config.cors.paths.push("sanctum/csrf-cookie".to_owned());
            config.cors.paths.push("broadcasting/auth".to_owned());
            if env.get::<String>("SESSION_COOKIE").is_none() {
                config.session.cookie = "dogeow_rust_session".to_owned();
            }
            if env.get::<String>("SESSION_DRIVER").is_none() {
                config.session.driver = SessionDriver::Memory;
            }
        })
        .with_schedule(|schedule, _| scheduler::schedule(schedule))
        .with_routing(|routing, _| {
            routing.web(auth::web_routes).api(api_routes).health("/up");
        })
        .with_middleware(|middleware, _| {
            middleware.api(auth::api_middleware);
            middleware.trust_proxies(["127.0.0.1", "::1"]);
        })
}

fn api_routes(route: &mut Router) {
    auth::routes(route);
    nav::routes(route);
    todo::routes(route);
    knowledge::routes(route);
    ai_translate::routes(route);
    note::routes(route);
    book::routes(route);
    upload::routes(route);
    cloud::routes(route);
    dashboard::routes(route);
    realtime::routes(route);
    notification::routes(route);
    web_title::routes(route);
    word::routes(route);
    music::routes(route);
    thing::routes(route);
}
