use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub(crate) async fn resolve_public(host: &str, port: u16) -> laravel::Result<Vec<SocketAddr>> {
    let addresses = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| laravel::Error::msg("解析外部服务超时"))??
    .collect::<Vec<_>>();
    if addresses.is_empty() || addresses.iter().any(|address| !is_public(address.ip())) {
        return Err(laravel::Error::msg("外部服务没有可用的公网地址"));
    }
    Ok(addresses)
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [192, 0, 0 | 2, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
        ),
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            (segments[0] & 0xe000) == 0x2000
                && !matches!(
                    segments,
                    [0x2001, 0x0db8, ..] | [0x2001, 0x0000..=0x01ff, ..] | [0x2002, ..]
                )
        }
    }
}
