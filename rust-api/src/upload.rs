use laravel::axum::{Extension, extract::Query};
use laravel::config::{Config, Env};
use laravel::http::{
    UploadedFile,
    middleware::{LimitUploads, Throttle},
};
use laravel::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::api::{failure, invalid, message};
use crate::auth::{Principal, require_user};
use crate::media::{self, Files, Picture};

pub(crate) mod background;
mod jobs;

pub fn configure(config: &mut Config, env: &Env) {
    background::configure(config, env);
}

#[laravel::input]
#[validate(anyone)]
struct Batch {
    #[validate(required.message("请选择要上传的图片。"), max_items(20), each(max_kilobytes(20480)))]
    images: Vec<UploadedFile>,
    remove_bg: Option<bool>,
}

#[laravel::input]
#[validate(anyone)]
struct Vision {
    #[validate(required.message("请选择要上传的图片"), max_kilobytes(20480))]
    image: UploadedFile,
}

#[derive(Deserialize)]
struct StatusQuery {
    path: Option<String>,
}

pub fn routes(route: &mut Router) {
    route.middleware(require_user).group(|route| {
        route.post("/upload/images", batch).middleware((
            Throttle::per_minute(20).bucket("upload-images"),
            LimitUploads::megabytes(404),
        ));
        route.get("/upload/images/rmbg-status", status);
        route.post("/vision/upload", vision).middleware((
            Throttle::per_minute(5).bucket("vision-upload"),
            LimitUploads::megabytes(24),
        ));
    });
}

async fn batch(
    Extension(user): Extension<Principal>,
    Valid(input): Valid<Batch>,
) -> laravel::Result<Response> {
    let mut files = Files::default();
    let remove_bg = input.remove_bg.unwrap_or(false) && background::enabled();
    let owner_id = user.user_id;
    let mut results = Vec::with_capacity(input.images.len());
    let mut jobs = Vec::with_capacity(input.images.len());
    for (index, image) in input.images.iter().enumerate() {
        let bytes = image.bytes().await?;
        let Some(extension) = image.client_extension().map(str::to_ascii_lowercase) else {
            return Ok(invalid(&format!("images.{index}"), "上传文件必须是图片。"));
        };
        let Ok(kind) = media::detect(&bytes) else {
            return Ok(invalid(&format!("images.{index}"), "上传文件必须是图片。"));
        };
        let allowed = if kind == Picture::Heif {
            matches!(extension.as_str(), "heic" | "heif") && heif_dl::available().is_ok()
        } else {
            media::format(&extension).is_some()
        };
        if !allowed {
            return Ok(invalid(&format!("images.{index}"), "图片格式不受支持。"));
        }
        let base = format!("uploads/{owner_id}/{}", laravel::str::random(32));
        let output = if kind == Picture::Heif {
            "jpg"
        } else {
            extension.as_str()
        };
        let path = format!("{base}.{output}");
        let origin = format!("{base}-origin.{extension}");
        files.create(&origin, &bytes)?;
        let origin_url = url(&origin);
        let mut result = json!({
            "path": path, "origin_path": origin, "url": origin_url, "origin_url": origin_url,
            "thumbnail_url": origin_url, "processing": true
        });
        if remove_bg {
            result["rmbg_status"] = json!("pending");
        }
        results.push(result);
        jobs.push(jobs::Renditions {
            owner_id,
            origin,
            path,
            remove_bg,
        });
    }
    // 一旦首个任务入队，原图就由 worker 使用。后续入队失败也不能回滚它的文件。
    files.commit();
    let mut accepted = Vec::with_capacity(results.len());
    for (job, result) in jobs.into_iter().zip(results) {
        let source = job.path.clone();
        let origin = job.origin.clone();
        let dispatch = async {
            if job.remove_bg {
                background::status_event(owner_id, &source, "pending", None, None).await?;
            }
            job.dispatch().await?;
            Ok::<(), laravel::Error>(())
        }
        .await;
        match dispatch {
            Ok(()) => accepted.push(result),
            Err(error) => {
                tracing::error!(%error, path = source, "图片处理任务入队失败");
                let mut cleanup = Files::default();
                if cleanup.delete_after_commit(&origin).is_ok() {
                    cleanup.commit();
                }
            }
        }
    }
    if accepted.is_empty() {
        return Ok(message(
            StatusCode::INTERNAL_SERVER_ERROR,
            "所有图片上传失败",
        ));
    }
    Ok(Json(accepted).into_response())
}

async fn status(
    Extension(user): Extension<Principal>,
    Query(query): Query<StatusQuery>,
) -> laravel::Result<Response> {
    let Some(path) = query
        .path
        .as_deref()
        .filter(|path| path.starts_with("uploads/"))
    else {
        return Ok(message(StatusCode::BAD_REQUEST, "无效的图片路径"));
    };
    if media::filename_under(path, &format!("uploads/{}/", user.user_id)).is_none() {
        return Ok(message(StatusCode::FORBIDDEN, "无权访问该图片"));
    }
    let found = laravel::cache::get::<serde_json::Value>(&background::status_key(path)).await?;
    Ok(Json(found.unwrap_or_else(|| json!({ "status": "unknown" }))).into_response())
}

async fn vision(Valid(input): Valid<Vision>) -> laravel::Result<Response> {
    let bytes = input.image.bytes().await?;
    let Ok(kind) = media::detect(&bytes) else {
        return Ok(invalid("image", "上传文件必须是图片"));
    };
    let (extension, mime) = if kind == Picture::Heif
        && (input
            .image
            .client_extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("heif"))
            || input
                .image
                .client_content_type()
                .is_some_and(|mime| mime.starts_with("image/heif")))
    {
        ("heif", "image/heif")
    } else {
        (kind.extension(), kind.mime())
    };
    let path = format!("vision/vision-{}.{extension}", laravel::str::uuid());
    match crate::upyun::upload(&path, mime, bytes).await {
        Ok(url) => Ok(Json(json!({ "success": true, "data": { "url": url } })).into_response()),
        Err(error) => {
            tracing::error!(%error, "Vision 上传至又拍云失败");
            Ok(failure(StatusCode::INTERNAL_SERVER_ERROR, "又拍云上传失败"))
        }
    }
}

pub(super) fn url(path: &str) -> String {
    let config = laravel::config();
    format!("{}/storage/{path}", config.app.url.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::http::client::{self, Attachment};
    use laravel::testing::prelude::*;

    fn app() -> Application {
        crate::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env(
                "DATABASE_URL",
                std::env::var("DOGEOW_TEST_POSTGRES_URL").expect("需要独立测试库"),
            )
            .with_env("DB_CONNECTION", "postgres")
            .with_env("UPYUN_BUCKET", "vision-fixture")
            .with_env("UPYUN_OPERATOR", "fixture-operator")
            .with_env("UPYUN_PASSWORD", "fixture-password")
            .with_env("UPYUN_DOMAIN", "https://cdn.example.test")
            .create()
    }

    #[laravel::test(app = app)]
    #[ignore = "需要独立 PostgreSQL 测试库"]
    async fn vision_checks_auth_and_sends_signed_binary(app: Application) {
        let fake = client::fake()
            .with("https://v0.api.upyun.com/vision-fixture/vision/*", 200)
            .prevent_stray_requests();
        app.post("/api/vision/upload")
            .attach("image", Attachment::fake_image("fixture.png", 16, 16))
            .await
            .assert_status(401);
        let email = format!("vision-{}@example.test", laravel::str::random(10));
        let actor = app
            .post("/api/register")
            .json(json!({
                "name": "vision fixture", "email": email, "password": "test-password",
                "password_confirmation": "test-password"
            }))
            .await;
        actor.assert_status(201);
        let credentials = actor.json();
        let token = credentials["data"]["token"].as_str().unwrap();
        app.post("/api/vision/upload")
            .token(token)
            .attach("image", Attachment::fake("bad.png", 1))
            .await
            .assert_status(422);
        let response = app
            .post("/api/vision/upload")
            .token(token)
            .attach("image", Attachment::fake_image("fixture.png", 16, 16))
            .await;
        response
            .assert_ok()
            .assert_json_path("success", true)
            .assert_json_path_where("data.url", |url: String| {
                url.starts_with("https://cdn.example.test/vision/") && url.ends_with(".png")
            });
        fake.assert_sent_count(1);
        fake.assert_sent(|request| {
            use base64::{Engine, engine::general_purpose::STANDARD};
            use hmac::{Hmac, KeyInit, Mac};
            use md5::{Digest, Md5};
            use sha1::Sha1;
            let path = url::Url::parse(request.url()).unwrap();
            let digest = hex::encode(Md5::digest(request.body()));
            let key = hex::encode(Md5::digest(b"fixture-password"));
            let date = request.header("date").unwrap();
            let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).unwrap();
            mac.update(format!("PUT&{}&{date}&{digest}", path.path()).as_bytes());
            let expected = format!(
                "UPYUN fixture-operator:{}",
                STANDARD.encode(mac.finalize().into_bytes())
            );
            request.has_header("content-md5", &digest)
                && request.has_header("authorization", &expected)
                && request.has_header("content-type", "image/png")
                && request.body().starts_with(b"\x89PNG")
        });
    }
}
