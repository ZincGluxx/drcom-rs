use super::*;
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
};
use url::Url;

pub(super) enum Source {
    Github,
    Mirror(String),
    #[cfg(test)]
    Fixture(String),
}
impl Source {
    pub(super) fn label(&self) -> String {
        match self {
            Self::Github => "GitHub 官方".into(),
            Self::Mirror(prefix) => format!("镜像 {}", prefix.trim_start_matches("https://")),
            #[cfg(test)]
            Self::Fixture(prefix) => prefix.clone(),
        }
    }
}

pub(super) fn sources(settings: &Settings) -> Result<Vec<Source>> {
    let mut available = vec![Source::Github];
    let prefix = settings.mirror.trim().trim_end_matches('/');
    if !prefix.is_empty() {
        let url = Url::parse(prefix).map_err(|_| "镜像地址无效")?;
        if !prefix
            .strip_prefix("https://")
            .is_some_and(|host| !host.contains('/'))
            || url.scheme() != "https"
            || url.host_str().is_none()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || !url.username().is_empty()
            || url.password().is_some()
            || prefix.contains(['@', '\\', '%'])
            || prefix.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("请输入不含账号、路径和访问令牌的 HTTPS 镜像地址".into());
        }
        if settings.mirrors_enabled {
            available.push(Source::Mirror(url.origin().ascii_serialization()))
        }
    } else if !settings.mirror.is_empty() {
        return Err("镜像地址无效".into());
    }
    Ok(available)
}
pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err("已取消更新操作".into());
    }
    Ok(())
}
pub(super) fn request(
    source: &Source,
    original: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Response> {
    let url = match source {
        Source::Github => original.to_owned(),
        Source::Mirror(prefix) => format!("{prefix}/{original}"),
        #[cfg(test)]
        Source::Fixture(prefix) => format!("{prefix}/{original}"),
    };
    #[cfg(not(test))]
    let secure = true;
    #[cfg(test)]
    let secure = !matches!(source, Source::Fixture(_));
    let builder = Client::builder()
        .https_only(secure)
        .redirect(Policy::limited(6))
        .referer(false)
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        .user_agent(concat!("DrCom-Campus/", env!("CARGO_PKG_VERSION")));
    // Loopback fixtures must never go through a configured system proxy.
    #[cfg(test)]
    let builder = if secure { builder } else { builder.no_proxy() };
    let client = builder.build().map_err(|_| "无法初始化 HTTPS 客户端")?;
    // Bound the whole metadata request. Large packages only need the
    // blocking client's per-read timeout so slow downloads can progress.
    let metadata = original.ends_with("/releases/latest") || original.ends_with(".sha256");
    let deadline = std::time::Instant::now() + timeout;
    let mut delays = [150, 300, 600, 1200].into_iter();
    let response = loop {
        check_cancel(cancel)?;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err("更新请求超时，请检查网络或代理设置".into());
        }
        let mut req = client.get(&url);
        if metadata {
            req = req.timeout(remaining);
        }
        // Only replay GETs before consuming a body. Never weaken TLS or change proxies.
        let result = req.send();
        check_cancel(cancel)?;
        match result {
            Ok(r) if matches!(r.status().as_u16(), 502..=504) && delays.len() > 0 => {}
            Ok(r) => break r,
            Err(e) if e.is_connect() && delays.len() > 0 => {}
            Err(e) if e.is_timeout() => return Err("更新请求超时，请检查网络或代理设置".into()),
            Err(e) if e.is_connect() => {
                return Err("无法建立 HTTPS 连接，请检查网络或代理设置".into());
            }
            Err(_) => return Err("更新请求失败，请检查网络后重试".into()),
        }
        let delay = delays.next().expect("retry budget checked");
        for _ in 0..delay / 50 {
            check_cancel(cancel)?;
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    };
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    if response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("html"))
    {
        return Err("更新源返回网页而非发布文件".into());
    }
    Ok(response)
}
