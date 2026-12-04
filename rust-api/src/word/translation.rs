use laravel::http::{client, middleware::Throttle};
use laravel::prelude::*;
use serde_json::{Value, json};

pub(super) fn routes(route: &mut Router) {
    route
        .post("/word/translate", translate)
        .middleware(Throttle::per_minute(30).bucket("word-translate"));
}

#[laravel::input]
#[validate(anyone)]
struct Input {
    #[validate(required.message("请输入要翻译的文本"), max_length(2000).message("文本过长"))]
    text: String,
    #[validate(regex("(?i)^[a-z]{2}\\|[a-z]{2}$").message("语言对格式无效"))]
    langpair: Option<String>,
}

async fn translate(Valid(input): Valid<Input>) -> Response {
    let text = input.text.trim();
    if text.is_empty() {
        return result("");
    }
    let langpair = input.langpair.as_deref().unwrap_or("en|zh");
    let response = match client::get("https://api.mymemory.translated.net/get")
        .header("Accept", "application/json")
        .query([("q", text), ("langpair", langpair)])
        .timeout(12.seconds())
        .await
    {
        Ok(response) if response.successful() => response,
        Ok(_) => return error("翻译服务请求失败"),
        Err(_) => return error("翻译服务暂时不可用"),
    };
    let translated = response.json::<Value>().ok().and_then(|value| {
        value["responseData"]["translatedText"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    });
    translated
        .as_deref()
        .map_or_else(|| error("翻译结果无效"), result)
}

fn result(text: &str) -> Response {
    Json(json!({ "success": true, "data": { "text": text } })).into_response()
}

fn error(message: &str) -> Response {
    crate::api::failure(StatusCode::BAD_GATEWAY, message)
}
