use laravel::broadcast;
use laravel::config::{Config, Env};
use laravel::http::client;
use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use serde_json::json;

struct Index {
    url: Option<String>,
    token: Option<String>,
}

pub fn configure(config: &mut Config, env: &Env) {
    config.set(Index {
        url: env.get("KNOWLEDGE_BUILD_INDEX_URL"),
        token: env.get("KNOWLEDGE_BUILD_INDEX_TOKEN"),
    });
}

#[derive(Queueable)]
struct Rebuild;

#[job(
    name = "dogeow.knowledge-index",
    queue = "dogeow-rust",
    tries = 2,
    timeout = 300.seconds(),
    debounce_for = 10.seconds(),
    max_wait = 120.seconds(),
)]
impl Rebuild {
    async fn handle(self) -> laravel::Result<()> {
        let config = laravel::config();
        let settings = config.section::<Index>();
        let Some(url) = settings.url.as_deref() else {
            return Ok(());
        };
        let mut post = client::post(url)
            .accept_json()
            .timeout(290.seconds())
            .json(json!({ "force": true }));
        if let Some(token) = settings.token.as_deref() {
            post = post.token(token);
        }
        let response = post.await?;
        if !response.successful() {
            return Err(laravel::Error::msg(format!(
                "知识索引构建失败，HTTP {}",
                response.status()
            )));
        }
        let updated_at = laravel::now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string();
        broadcast::public("knowledge-index")
            .send_now(
                "knowledge.index.updated",
                json!({ "updated_at": updated_at }),
            )
            .await?;
        Ok(())
    }
}

pub(super) async fn notify() -> laravel::Result<()> {
    if laravel::config().section::<Index>().url.is_some() {
        Rebuild.dispatch().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://frontend.example.test/api/knowledge/build-index";

    fn app() -> Application {
        crate::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("QUEUE_CONNECTION", "sync")
            .with_env("KNOWLEDGE_BUILD_INDEX_URL", URL)
            .with_env("KNOWLEDGE_BUILD_INDEX_TOKEN", "fixture-index-token")
            .create()
    }

    #[laravel::test(app = app)]
    async fn job_requests_next_index_and_broadcasts_on_success(
        _app: Application,
    ) -> laravel::Result<()> {
        let http = client::fake().with(URL, 200).prevent_stray_requests();
        let events = broadcast::fake();
        notify().await?;
        http.assert_sent_count(1);
        http.assert_sent(|request| {
            request.url() == URL
                && request.data() == json!({ "force": true })
                && request.has_header("Authorization", "Bearer fixture-index-token")
        });
        let notices = events.broadcast_named("knowledge.index.updated");
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].channels, ["knowledge-index"]);
        assert!(notices[0].payload["updated_at"].is_string());
        Ok(())
    }
}
