use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use laravel::cache;
use laravel::config::{Config, Env};
use laravel::http::header;
use laravel::prelude::*;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{binary, upyun};

pub(crate) const CACHE_KEY: &str = "musics:upyun:/music:v3";
pub(crate) const CACHE_TTL_SECONDS: i64 = 21600;

struct Directory(PathBuf);

pub fn configure(config: &mut Config, env: &Env) {
    config.set(Directory(
        env.get("MUSIC_DIRECTORY")
            .unwrap_or_else(|| "public/musics".into()),
    ));
}

pub fn routes(route: &mut Router) {
    route.get("/musics", index);
    route.get("/musics/lyrics/{filename}", lyrics);
    route.get("/musics/{filename}", download);
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    name: String,
    /// 按「歌名 - 歌手」从文件名解析出的歌名
    title: String,
    /// 歌手，文件名里没有时为 null
    artist: Option<String>,
    /// 与音频同名的封面图片地址
    cover: Option<String>,
    path: String,
    size: i64,
    extension: String,
    has_lyrics: bool,
}

async fn index() -> laravel::Result<Response> {
    if !upyun::configured() {
        return Ok(error(StatusCode::SERVICE_UNAVAILABLE, "又拍云未配置"));
    }
    let tracks = cache::remember(CACHE_KEY, CACHE_TTL_SECONDS.seconds(), async || {
        let files = upyun::list("/music").await?;
        let lyrics: HashSet<_> = files
            .iter()
            .filter_map(|file| {
                let (name, extension) = split_name(&file.name)?;
                extension.eq_ignore_ascii_case("lrc").then_some(name)
            })
            .collect();
        // 与音频同名的图片作为封面，如「晴天 - 周杰伦.jpg」
        let covers: HashMap<_, _> = files
            .iter()
            .filter_map(|file| {
                let (name, extension) = split_name(&file.name)?;
                is_cover_extension(extension).then_some((name, file.name.as_str()))
            })
            .collect();
        Ok(files
            .iter()
            .filter_map(|file| {
                let (name, extension) = split_name(&file.name)?;
                let extension = extension.to_ascii_lowercase();
                audio_mime(&extension)?;
                let (title, artist) = parse_track_name(name);
                Some(Track {
                    has_lyrics: lyrics.contains(name),
                    name: name.to_owned(),
                    title,
                    artist,
                    cover: covers
                        .get(name)
                        .map(|cover| upyun::public_url(&format!("/music/{cover}"))),
                    path: upyun::public_url(&format!("/music/{}", file.name)),
                    size: file.length,
                    extension,
                })
            })
            .collect::<Vec<_>>())
    })
    .await?;
    Ok(Json(tracks).into_response())
}

async fn lyrics(Params(filename): Params<String>) -> laravel::Result<Response> {
    if !upyun::configured() {
        return Ok(error(StatusCode::SERVICE_UNAVAILABLE, "又拍云未配置"));
    }
    if !valid_name(&filename) {
        return Ok(error(StatusCode::NOT_FOUND, "歌词不存在"));
    }
    let name = split_name(&filename).map_or(filename.as_str(), |(name, _)| name);
    let response = upyun::read(&format!("/music/{name}.lrc")).await?;
    let status = response.status();
    if status == StatusCode::NOT_FOUND {
        return Ok(error(status, "歌词不存在"));
    }
    if !response.successful() {
        return Ok(error(status, "歌词读取失败"));
    }
    Ok(Response::new(response.bytes().clone())
        .with_header(header::CONTENT_TYPE, "text/plain; charset=UTF-8")
        .with_header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .with_header(header::CACHE_CONTROL, "public, max-age=300"))
}

async fn download(Params(filename): Params<String>, request: Request) -> laravel::Result<Response> {
    let Some((_, extension)) = split_name(&filename) else {
        return Ok(error(StatusCode::NOT_FOUND, "文件不存在"));
    };
    let Some(mime) = audio_mime(&extension.to_ascii_lowercase()) else {
        return Ok(error(StatusCode::NOT_FOUND, "文件不存在"));
    };
    let config = laravel::config();
    let Some(file) = binary::open_under(&config.section::<Directory>().0, &filename)? else {
        return Ok(error(StatusCode::NOT_FOUND, "文件不存在"));
    };
    binary::reply(
        file,
        &filename,
        mime,
        true,
        "public, max-age=3600",
        &request,
        binary::RangeStyle::LegacyMusic,
    )
    .await
}

fn valid_name(filename: &str) -> bool {
    !matches!(filename, "" | "." | "..") && !filename.contains(['/', '\\', '\0'])
}

fn split_name(filename: &str) -> Option<(&str, &str)> {
    if !valid_name(filename) {
        return None;
    }
    let path = Path::new(filename);
    Some((path.file_stem()?.to_str()?, path.extension()?.to_str()?))
}

/// 按「歌名 - 歌手」解析文件名；没有「 - 」时退回第一个「-」，拆不出两段则歌手为空
fn parse_track_name(name: &str) -> (String, Option<String>) {
    let separator = if name.contains(" - ") { " - " } else { "-" };
    match name.split_once(separator) {
        Some((title, artist)) if !title.trim().is_empty() && !artist.trim().is_empty() => {
            (title.trim().to_owned(), Some(artist.trim().to_owned()))
        }
        _ => (name.trim().to_owned(), None),
    }
}

fn is_cover_extension(extension: &str) -> bool {
    ["jpg", "jpeg", "png", "webp"]
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
}

fn audio_mime(extension: &str) -> Option<&'static str> {
    match extension {
        "mp3" => Some("audio/mpeg"),
        "ogg" => Some("audio/ogg"),
        "wav" => Some("audio/wav"),
        "flac" => Some("audio/flac"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        _ => None,
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[cfg(test)]
mod tests {
    use laravel::http::client;
    use laravel::testing::prelude::*;
    use serde_json::json;

    fn app() -> Application {
        crate::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("UPYUN_BUCKET", "music-fixture")
            .with_env("UPYUN_OPERATOR", "fixture-operator")
            .with_env("UPYUN_PASSWORD", "fixture-password")
            .with_env("UPYUN_DOMAIN", "https://cdn.example.test")
            .create()
    }

    #[laravel::test(app = app)]
    async fn lists_tracks_and_reads_lyrics_with_upyun_signatures(app: Application) {
        let fake = client::fake()
            .with("https://v0.api.upyun.com/music-fixture/music", |request: &client::Request| {
                assert!(request.has_header("x-list-limit", "1000"));
                if request.has_header("x-list-iter", "next-page") {
                    client::response().json(json!({
                        "files": [{"name": "雨 + 曲.lrc", "length": 88}, {"name": "cover.jpg", "length": 102}],
                        "iter": "g2gCZAAEbmV4dGQAA2VvZg",
                    }))
                } else {
                    client::response().header("x-upyun-list-iter", "next-page").json(json!({
                        "files": [{"name": "雨 + 曲.MP3", "length": 256}],
                    }))
                }
            })
            .with("https://v0.api.upyun.com/music-fixture/music/%E9%9B%A8%20%2B%20%E6%9B%B2.lrc",
                client::response().body("[00:00.00]雨曲"))
            .with("https://v0.api.upyun.com/music-fixture/music/unknown.lrc", 404)
            .prevent_stray_requests();

        let tracks = json!([{
            "name": "雨 + 曲", "title": "雨 + 曲", "artist": null, "cover": null,
            "path": "https://cdn.example.test/music/%E9%9B%A8%20%2B%20%E6%9B%B2.MP3",
            "size": 256, "extension": "mp3", "hasLyrics": true
        }]);
        app.get("/api/musics")
            .await
            .assert_ok()
            .assert_exact_json(tracks.clone());
        app.get("/api/musics")
            .await
            .assert_ok()
            .assert_exact_json(tracks);
        fake.assert_sent_count(2);
        app.get("/api/musics/lyrics/%E9%9B%A8%20%2B%20%E6%9B%B2.MP3")
            .await
            .assert_ok()
            .assert_header("cache-control", "public, max-age=300")
            .assert_see("[00:00.00]雨曲");
        app.get("/api/musics/lyrics/unknown.mp3")
            .await
            .assert_not_found();
        fake.assert_sent_count(4);
        fake.assert_sent(|request| {
            use base64::{Engine, engine::general_purpose::STANDARD};
            use hmac::{Hmac, KeyInit, Mac};
            use md5::{Digest, Md5};
            use sha1::Sha1;
            let url = url::Url::parse(request.url()).unwrap();
            let date = request.header("date").unwrap();
            let key = hex::encode(Md5::digest(b"fixture-password"));
            let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).unwrap();
            mac.update(format!("GET&{}&{date}", url.path()).as_bytes());
            let expected = format!(
                "UPYUN fixture-operator:{}",
                STANDARD.encode(mac.finalize().into_bytes())
            );
            url.path().ends_with("%2B%20%E6%9B%B2.lrc")
                && request.has_header("authorization", &expected)
        });
    }

    #[test]
    fn parses_title_and_artist_like_the_php_api() {
        use super::parse_track_name;
        assert_eq!(
            parse_track_name("晴天 - 周杰伦"),
            ("晴天".into(), Some("周杰伦".into()))
        );
        assert_eq!(
            parse_track_name("叹云兮-鞠婧祎"),
            ("叹云兮".into(), Some("鞠婧祎".into()))
        );
        assert_eq!(
            parse_track_name("辞·九门回忆 - 等什么君(邓寓君)"),
            ("辞·九门回忆".into(), Some("等什么君(邓寓君)".into()))
        );
        assert_eq!(parse_track_name("纯音乐"), ("纯音乐".into(), None));
        assert_eq!(parse_track_name("-无名"), ("-无名".into(), None));
    }

    #[laravel::test(app = app)]
    async fn lists_artist_and_same_name_cover(app: Application) {
        let _fake = client::fake()
            .with(
                "https://v0.api.upyun.com/music-fixture/music",
                |_: &client::Request| {
                    client::response().json(json!({
                        "files": [
                            {"name": "晴天 - 周杰伦.mp3", "length": 10},
                            {"name": "晴天 - 周杰伦.JPG", "length": 5},
                            {"name": "纯音乐.mp3", "length": 10},
                        ],
                    }))
                },
            )
            .prevent_stray_requests();

        app.get("/api/musics").await.assert_ok().assert_exact_json(json!([
            {
                "name": "晴天 - 周杰伦", "title": "晴天", "artist": "周杰伦",
                "cover": "https://cdn.example.test/music/%E6%99%B4%E5%A4%A9%20-%20%E5%91%A8%E6%9D%B0%E4%BC%A6.JPG",
                "path": "https://cdn.example.test/music/%E6%99%B4%E5%A4%A9%20-%20%E5%91%A8%E6%9D%B0%E4%BC%A6.mp3",
                "size": 10, "extension": "mp3", "hasLyrics": false
            },
            {
                "name": "纯音乐", "title": "纯音乐", "artist": null, "cover": null,
                "path": "https://cdn.example.test/music/%E7%BA%AF%E9%9F%B3%E4%B9%90.mp3",
                "size": 10, "extension": "mp3", "hasLyrics": false
            }
        ]));
    }
}
