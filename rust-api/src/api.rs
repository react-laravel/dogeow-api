use laravel::prelude::*;
use laravel::time::civil::DateTime;
use serde::{Serialize, Serializer};
use serde_json::json;

pub fn success(status: StatusCode, message: &str, data: impl Serialize) -> Response {
    (
        status,
        Json(json!({ "success": true, "message": message, "data": data })),
    )
        .into_response()
}

pub fn message(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "message": detail }))).into_response()
}

pub fn failure(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "success": false, "message": detail }))).into_response()
}

pub fn invalid(field: &str, detail: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "message": detail, "errors": { field: [detail] } })),
    )
        .into_response()
}

// PostgreSQL 导入的旧表使用小整数存布尔值，新迁移使用原生布尔值。
#[derive(Serialize)]
#[serde(transparent)]
pub struct LegacyFlag(bool);

impl LegacyFlag {
    pub fn value(&self) -> bool {
        self.0
    }
}

impl laravel::db::Decode for LegacyFlag {
    fn decode(row: &laravel::db::AnyRow, index: usize) -> laravel::Result<Self> {
        bool::decode(row, index)
            .or_else(|_| i64::decode(row, index).map(|value| value != 0))
            .map(Self)
    }
}

// PHP 将旧表中的上海本地无时区时间戳序列化为 UTC。
pub fn legacy_timestamp<S: Serializer>(
    value: &Option<DateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => {
            let zoned = value
                .in_tz("Asia/Shanghai")
                .map_err(serde::ser::Error::custom)?;
            serializer.serialize_str(&format!("{:.6}", zoned.timestamp()))
        }
        None => serializer.serialize_none(),
    }
}

pub(crate) fn pagination_windows(page: i64, last: i64) -> Vec<(i64, i64)> {
    if last < 14 {
        vec![(1, last)]
    } else if page <= 7 {
        vec![(1, 10), (last - 1, last)]
    } else if page > last - 7 {
        vec![(1, 2), (last - 9, last)]
    } else {
        vec![(1, 2), (page - 3, page + 3), (last - 1, last)]
    }
}
