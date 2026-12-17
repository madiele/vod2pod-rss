use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use actix_web::{http::header, web, HttpRequest, HttpResponse};
use futures::StreamExt;
use regex::Regex;
use reqwest::{header::HeaderMap, Url};
use serde::Deserialize;

use crate::provider::{self, MediaProvider, ProviderKind};

const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone)]
pub struct MediaProxy {
    sessions: Arc<RwLock<HashMap<String, ProxySession>>>,
    proxy_base_url: Url,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct StoredProxySession {
    provider_kind: ProviderKind,
    expires_at: i64,
    allowed_hosts: Vec<String>,
}

#[derive(Clone)]
struct ProxySession {
    provider_kind: ProviderKind,
    expires_at: Instant,
    allowed_hosts: HashSet<String>,
}

#[derive(Deserialize)]
pub struct ProxyQuery {
    token: String,
    url: Url,
}

impl MediaProxy {
    pub fn new(proxy_base_url: Url) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            proxy_base_url,
        }
    }

    pub async fn register(&self, provider_kind: ProviderKind, upstream: &Url) -> eyre::Result<Url> {
        let token = uuid::Uuid::new_v4().to_string();
        let now = Instant::now();
        let session = ProxySession {
            provider_kind,
            expires_at: now + SESSION_TTL,
            allowed_hosts: upstream
                .host_str()
                .into_iter()
                .map(|host| host.to_ascii_lowercase())
                .collect(),
        };
        self.store_session(&token, &session).await?;
        self.sessions
            .write()
            .expect("media proxy lock poisoned")
            .insert(token.clone(), session);

        let mut proxy_url = self.proxy_base_url.clone();
        proxy_url
            .query_pairs_mut()
            .append_pair("token", &token)
            .append_pair("url", upstream.as_str());
        Ok(proxy_url)
    }

    pub async fn serve(&self, request: HttpRequest, query: web::Query<ProxyQuery>) -> HttpResponse {
        let session = match self.load_session(&query.token).await {
            Ok(Some(session)) => session,
            Ok(None) => return HttpResponse::NotFound().finish(),
            Err(error) => return HttpResponse::ServiceUnavailable().body(error.to_string()),
        };
        let provider_kind = session.provider_kind;

        let query_host_allowed = Self::host_is_allowed(&session, &query.url);
        let query_provider_matches = provider::from(&query.url).kind() == provider_kind;
        if (!query_provider_matches
            && !(provider_kind == ProviderKind::Twitch && query_host_allowed))
            || !query_host_allowed
        {
            return HttpResponse::Forbidden().finish();
        }

        let mut headers = HeaderMap::new();
        for name in ["range", "if-range"] {
            if let Some(value) = request.headers().get(name) {
                if let Ok(value) = reqwest::header::HeaderValue::from_bytes(value.as_bytes()) {
                    headers.insert(name, value);
                }
            }
        }

        let response = match provider::safe_get_with_hosts(
            query.url.clone(),
            provider_kind,
            headers,
            Some(&session.allowed_hosts),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return HttpResponse::Forbidden().body(error.to_string()),
        };
        if let Some(host) = response.url().host_str() {
            if let Err(error) = self.add_allowed_host(&query.token, host).await {
                return HttpResponse::ServiceUnavailable().body(error.to_string());
            }
        }

        let status = actix_web::http::StatusCode::from_u16(response.status().as_u16())
            .unwrap_or(actix_web::http::StatusCode::BAD_GATEWAY);
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let is_playlist = content_type.contains("mpegurl")
            || content_type.contains("m3u")
            || response
                .url()
                .path()
                .to_ascii_lowercase()
                .ends_with(".m3u8")
            || response.url().path().to_ascii_lowercase().ends_with(".m3u");

        if is_playlist {
            let base_url = response.url().clone();
            let body = match response.text().await {
                Ok(body) => body,
                Err(error) => return HttpResponse::BadGateway().body(error.to_string()),
            };
            let rewritten = match self.rewrite_playlist(&body, &base_url, &query.token) {
                Ok(body) => body,
                Err(error) => return HttpResponse::BadGateway().body(error.to_string()),
            };
            return HttpResponse::build(status)
                .insert_header((header::CONTENT_TYPE, "application/vnd.apple.mpegurl"))
                .body(rewritten);
        }

        let mut builder = HttpResponse::build(status);
        builder.insert_header((header::CONTENT_TYPE, content_type));
        if let Some(value) = response.headers().get(reqwest::header::CONTENT_RANGE) {
            if let Ok(value) = value.to_str() {
                builder.insert_header(("content-range", value));
            }
        }
        if let Some(value) = response.headers().get(reqwest::header::ACCEPT_RANGES) {
            if let Ok(value) = value.to_str() {
                builder.insert_header(("accept-ranges", value));
            }
        }
        builder.streaming(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(actix_web::error::ErrorBadGateway)),
        )
    }

    fn rewrite_playlist(&self, body: &str, base_url: &Url, token: &str) -> eyre::Result<String> {
        let uri_pattern = Regex::new(r#"URI="([^"]+)""#)?;
        let mut output = String::with_capacity(body.len());

        for line in body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                let mut rewritten = String::new();
                let mut last = 0;
                for captures in uri_pattern.captures_iter(line) {
                    let capture = captures.get(0).unwrap();
                    let target = base_url.join(&captures[1])?;
                    rewritten.push_str(&line[last..capture.start()]);
                    rewritten.push_str("URI=\"");
                    rewritten.push_str(self.registered_url(token, &target)?.as_str());
                    rewritten.push('"');
                    last = capture.end();
                }
                rewritten.push_str(&line[last..]);
                output.push_str(&rewritten);
            } else {
                let target = base_url.join(trimmed)?;
                output.push_str(self.registered_url(token, &target)?.as_str());
            }
            output.push('\n');
        }

        Ok(output)
    }

    fn registered_url(&self, token: &str, upstream: &Url) -> eyre::Result<Url> {
        let session = self
            .sessions
            .read()
            .expect("media proxy lock poisoned")
            .get(token)
            .cloned()
            .ok_or_else(|| eyre::eyre!("media proxy session expired"))?;
        if !Self::host_is_allowed(&session, upstream) {
            return Err(eyre::eyre!("playlist target host is not allowed"));
        }
        let mut proxy_url = self.proxy_base_url.clone();
        proxy_url
            .query_pairs_mut()
            .append_pair("token", token)
            .append_pair("url", upstream.as_str());
        Ok(proxy_url)
    }

    fn host_is_allowed(session: &ProxySession, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        session.allowed_hosts.contains(&host.to_ascii_lowercase())
    }

    async fn add_allowed_host(&self, token: &str, host: &str) -> eyre::Result<()> {
        let session = {
            let mut sessions = self.sessions.write().expect("media proxy lock poisoned");
            let session = sessions
                .get_mut(token)
                .ok_or_else(|| eyre::eyre!("media proxy session expired"))?;
            session.allowed_hosts.insert(host.to_ascii_lowercase());
            session.clone()
        };
        self.store_session(token, &session).await
    }

    async fn load_session(&self, token: &str) -> eyre::Result<Option<ProxySession>> {
        if let Some(session) = self
            .sessions
            .read()
            .expect("media proxy lock poisoned")
            .get(token)
            .cloned()
        {
            if session.expires_at > Instant::now() {
                return Ok(Some(session));
            }
        }

        let mut redis = crate::get_redis_client().await?;
        let key = format!("vod2pod:media_proxy:{token}");
        let stored: Option<String> = redis::cmd("GET").arg(&key).query_async(&mut redis).await?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let stored: StoredProxySession = serde_json::from_str(&stored)?;
        let expires_at = Instant::now()
            .checked_add(Duration::from_secs(
                stored
                    .expires_at
                    .saturating_sub(chrono::Utc::now().timestamp()) as u64,
            ))
            .ok_or_else(|| eyre::eyre!("invalid media proxy session expiry"))?;
        let session = ProxySession {
            provider_kind: stored.provider_kind,
            expires_at,
            allowed_hosts: stored.allowed_hosts.into_iter().collect(),
        };
        self.sessions
            .write()
            .expect("media proxy lock poisoned")
            .insert(token.to_string(), session.clone());
        Ok(Some(session))
    }

    async fn store_session(&self, token: &str, session: &ProxySession) -> eyre::Result<()> {
        let remaining = session
            .expires_at
            .checked_duration_since(Instant::now())
            .ok_or_else(|| eyre::eyre!("media proxy session expired"))?;
        let expires_at = chrono::Utc::now().timestamp()
            + session
                .expires_at
                .saturating_duration_since(Instant::now())
                .as_secs() as i64;
        let stored = StoredProxySession {
            provider_kind: session.provider_kind,
            expires_at,
            allowed_hosts: session.allowed_hosts.iter().cloned().collect(),
        };
        let value = serde_json::to_string(&stored)?;
        let mut redis = crate::get_redis_client().await?;
        let key = format!("vod2pod:media_proxy:{token}");
        let _: () = redis::cmd("SET")
            .arg(key)
            .arg(value)
            .arg("EX")
            .arg(remaining.as_secs().max(1))
            .query_async(&mut redis)
            .await?;
        Ok(())
    }
}

pub async fn serve(
    proxy: web::Data<MediaProxy>,
    request: HttpRequest,
    query: web::Query<ProxyQuery>,
) -> HttpResponse {
    proxy.get_ref().serve(request, query).await
}
