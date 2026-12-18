use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

/// Resolve an IPv4 A record via DNS-over-HTTPS (Cloudflare 1.1.1.1 -> Google 8.8.8.8)
/// completely bypassing Windows `hosts` so direct mode never loops back to 127.0.0.1.
pub async fn resolve_a_bypass_hosts(host: &str) -> IpAddr {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1500))
        .build()
        .ok();

    if let Some(c) = client {
        let urls = [
            format!("https://1.1.1.1/dns-query?name={}&type=A", host),
            format!("https://8.8.8.8/resolve?name={}&type=A", host),
        ];
        for url in urls {
            if let Ok(resp) = c.get(&url).header("accept", "application/dns-json").send().await {
                if let Ok(json) = resp.json::<Value>().await {
                    if let Some(answers) = json.get("Answer").and_then(|v| v.as_array()) {
                        for ans in answers {
                            if ans.get("type").and_then(|v| v.as_u64()) == Some(1) {
                                if let Some(ip_str) = ans.get("data").and_then(|v| v.as_str()) {
                                    if let Ok(ip) = ip_str.parse::<IpAddr>() {
                                        if !ip.is_loopback() {
                                            return ip;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Fallback to known Discord Cloudflare anycast IPs if DoH is unreachable
    if host.contains("gateway") {
        IpAddr::V4(Ipv4Addr::new(162, 159, 136, 234))
    } else {
        IpAddr::V4(Ipv4Addr::new(162, 159, 135, 232))
    }
}
