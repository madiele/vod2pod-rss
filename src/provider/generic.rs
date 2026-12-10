use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
};

use async_trait::async_trait;
use log::error;
use regex::Regex;
use reqwest::{redirect::Policy, Client, Url};
use tokio::net::lookup_host;

use crate::configs::{conf, Conf, ConfName};

use super::MediaProvider;

const MAX_REDIRECTS: usize = 5;

pub struct GenericProvider;

#[derive(Debug, PartialEq, Eq)]
struct DomainRule {
    host: String,
    include_subdomains: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct TargetRule {
    scheme: String,
    host: String,
    port: u16,
    path: String,
    query: Option<String>,
}

#[async_trait]
impl MediaProvider for GenericProvider {
    async fn generate_rss_feed(&self, channel_url: Url) -> eyre::Result<String> {
        fetch_text(channel_url).await
    }

    async fn get_stream_url(&self, media_url: &Url) -> eyre::Result<Url> {
        self.validate_url(media_url).await?;
        resolve_final_url(media_url.to_owned()).await
    }

    async fn validate_url(&self, url: &Url) -> eyre::Result<()> {
        validate_url(url).await
    }

    fn domain_whitelist_regexes(&self) -> Vec<Regex> {
        get_generic_whitelist()
    }
}

pub async fn validate_url(url: &Url) -> eyre::Result<()> {
    resolve_authorized_url(url).await.map(|_| ())
}

pub async fn validate_public_url(url: &Url) -> eyre::Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(eyre::eyre!("only http and https URLs are supported"));
    }

    let addresses = resolve_addresses(url).await?;
    if addresses.iter().any(|address| !is_public(address.ip())) {
        return Err(eyre::eyre!("URL resolves to a non-public network address"));
    }

    Ok(())
}

async fn fetch_text(mut url: Url) -> eyre::Result<String> {
    for redirect_count in 0..=MAX_REDIRECTS {
        let client = client_for_url(&url).await?;
        let response = client.get(url.clone()).send().await?;

        if response.status().is_redirection() {
            if redirect_count == MAX_REDIRECTS {
                return Err(eyre::eyre!("too many redirects"));
            }

            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| eyre::eyre!("redirect response has no Location header"))?
                .to_str()?;
            url = url.join(location)?;
            continue;
        }

        return Ok(response.error_for_status()?.text().await?);
    }

    unreachable!("redirect loop always returns or continues within the limit")
}

async fn resolve_final_url(mut url: Url) -> eyre::Result<Url> {
    for redirect_count in 0..=MAX_REDIRECTS {
        let client = client_for_url(&url).await?;
        let response = client
            .get(url.clone())
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send()
            .await?;

        if response.status().is_redirection() {
            if redirect_count == MAX_REDIRECTS {
                return Err(eyre::eyre!("too many redirects"));
            }

            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| eyre::eyre!("redirect response has no Location header"))?
                .to_str()?;
            url = url.join(location)?;
            continue;
        }

        return Ok(url);
    }

    unreachable!("redirect loop always returns or continues within the limit")
}

async fn client_for_url(url: &Url) -> eyre::Result<Client> {
    let address = resolve_authorized_url(url)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| eyre::eyre!("URL has no resolved addresses"))?;
    let host = url
        .host_str()
        .ok_or_else(|| eyre::eyre!("URL has no host"))?;

    Ok(Client::builder()
        .redirect(Policy::none())
        .resolve(host, SocketAddr::new(address.ip(), address.port()))
        .build()?)
}

async fn resolve_authorized_url(url: &Url) -> eyre::Result<Vec<SocketAddr>> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(eyre::eyre!("only http and https URLs are supported"));
    }

    let (domains, targets) = configured_rules()?;
    let explicitly_allowed_target = targets.iter().any(|target| target.matches(url));
    let allowed_domain = domains.iter().any(|domain| domain.matches(url));

    if !explicitly_allowed_target && !allowed_domain {
        return Err(eyre::eyre!(
            "URL host is not in VALID_URL_DOMAINS or VALID_URL_TARGETS"
        ));
    }

    let addresses = resolve_addresses(url).await?;
    if !explicitly_allowed_target && addresses.iter().any(|address| !is_public(address.ip())) {
        return Err(eyre::eyre!("URL resolves to a non-public network address"));
    }

    Ok(addresses)
}

async fn resolve_addresses(url: &Url) -> eyre::Result<Vec<SocketAddr>> {
    let host = url
        .host_str()
        .ok_or_else(|| eyre::eyre!("URL has no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| eyre::eyre!("URL has no known port"))?;
    let addresses: Vec<_> = lookup_host((host, port))
        .await?
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    if addresses.is_empty() {
        return Err(eyre::eyre!("URL host did not resolve"));
    }

    Ok(addresses)
}

fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            !address.is_loopback()
                && !address.is_private()
                && !address.is_link_local()
                && !address.is_unspecified()
                && !address.is_broadcast()
                && !address.is_multicast()
        }
        IpAddr::V6(address) => {
            !address.is_loopback()
                && !address.is_unique_local()
                && !address.is_unicast_link_local()
                && !address.is_unspecified()
                && !address.is_multicast()
                && address.to_ipv4().map_or(true, is_public_v4)
        }
    }
}

fn is_public_v4(address: std::net::Ipv4Addr) -> bool {
    !address.is_loopback()
        && !address.is_private()
        && !address.is_link_local()
        && !address.is_unspecified()
        && !address.is_broadcast()
        && !address.is_multicast()
}

impl DomainRule {
    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        host.eq_ignore_ascii_case(&self.host)
            || (self.include_subdomains
                && host
                    .to_ascii_lowercase()
                    .ends_with(&format!(".{}", self.host)))
    }
}

impl TargetRule {
    fn matches(&self, url: &Url) -> bool {
        let port = url
            .port_or_known_default()
            .is_some_and(|url_port| url_port == self.port);
        let path = if self.path.ends_with("/*") {
            url.path().starts_with(self.path.trim_end_matches('*'))
        } else {
            url.path() == self.path
        };
        let query = self
            .query
            .as_ref()
            .map_or(true, |query| url.query() == Some(query.as_str()));

        url.scheme().eq_ignore_ascii_case(&self.scheme)
            && url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(&self.host))
            && port
            && path
            && query
    }
}

fn configured_rules() -> eyre::Result<(Vec<DomainRule>, Vec<TargetRule>)> {
    let domains = conf().get(ConfName::ValidUrlDomains)?;
    let domains = domains
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(parse_domain_rule)
        .collect::<eyre::Result<Vec<_>>>()?;

    let targets = conf().get(ConfName::ValidUrlTargets)?;
    let targets = targets
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(parse_target_rule)
        .collect::<eyre::Result<Vec<_>>>()?;

    Ok((domains, targets))
}

fn parse_domain_rule(value: &str) -> eyre::Result<DomainRule> {
    let (value, include_subdomains) = value
        .strip_prefix("*.")
        .map_or((value, false), |value| (value, true));
    let host = if value.contains("://") {
        let url = Url::parse(value)?;
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(eyre::eyre!(
                "domain entries may not contain a path or query"
            ));
        }
        url.host_str()
            .ok_or_else(|| eyre::eyre!("domain entry has no host"))?
            .to_string()
    } else {
        value.trim_end_matches('/').to_string()
    };

    if host.is_empty() || host.contains('/') || host.contains('@') {
        return Err(eyre::eyre!("invalid domain entry"));
    }

    Ok(DomainRule {
        host: host.to_ascii_lowercase(),
        include_subdomains,
    })
}

fn parse_target_rule(value: &str) -> eyre::Result<TargetRule> {
    let url = Url::parse(value)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(eyre::eyre!("target entries must use http or https"));
    }
    if url.fragment().is_some() {
        return Err(eyre::eyre!("target entries may not contain fragments"));
    }

    Ok(TargetRule {
        scheme: url.scheme().to_ascii_lowercase(),
        host: url
            .host_str()
            .ok_or_else(|| eyre::eyre!("target entry has no host"))?
            .to_ascii_lowercase(),
        port: url
            .port_or_known_default()
            .ok_or_else(|| eyre::eyre!("target entry has no known port"))?,
        path: url.path().to_string(),
        query: url.query().map(str::to_string),
    })
}

fn get_generic_whitelist() -> Vec<Regex> {
    let domains = match conf().get(ConfName::ValidUrlDomains).and_then(|value| {
        value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(parse_domain_rule)
            .collect::<eyre::Result<Vec<_>>>()
    }) {
        Ok(domains) => domains,
        Err(error) => {
            error!("invalid VALID_URL_DOMAINS configuration: {error}");
            return Vec::new();
        }
    };

    domains
        .into_iter()
        .filter_map(|domain| {
            let host = regex::escape(&domain.host);
            let host = if domain.include_subdomains {
                format!("(?:[^./]+\\.)*{host}")
            } else {
                host
            };
            Regex::new(&format!(r"^https?://{host}(?::\d+)?(?:/|$)")).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_domain_matches_only_the_host() {
        let rule = DomainRule {
            host: "example.com".to_string(),
            include_subdomains: false,
        };

        assert!(rule.matches(&Url::parse("https://example.com/feed.xml").unwrap()));
        assert!(!rule.matches(&Url::parse("https://example.com.evil.test/feed.xml").unwrap()));
        assert!(!rule.matches(&Url::parse("https://evil.test/?next=example.com").unwrap()));
    }

    #[test]
    fn wildcard_domain_matches_subdomains() {
        let rule = parse_domain_rule("*.example.com").unwrap();

        assert!(rule.matches(&Url::parse("https://feeds.example.com/feed.xml").unwrap()));
        assert!(rule.matches(&Url::parse("https://example.com/feed.xml").unwrap()));
        assert!(!rule.matches(&Url::parse("https://example.com.evil.test/feed.xml").unwrap()));
    }

    #[test]
    fn target_rule_can_explicitly_allow_a_private_endpoint() {
        let rule = parse_target_rule("http://127.0.0.1:9000/feed.xml").unwrap();

        assert!(rule.matches(&Url::parse("http://127.0.0.1:9000/feed.xml").unwrap()));
        assert!(!rule.matches(&Url::parse("http://127.0.0.1:9001/feed.xml").unwrap()));
        assert!(!rule.matches(&Url::parse("http://127.0.0.1:9000/other.xml").unwrap()));
    }

    #[test]
    fn media_extensions_do_not_authorize_a_url() {
        let rule = parse_domain_rule("example.com").unwrap();

        assert!(!rule.matches(&Url::parse("http://127.0.0.1/secret.mp3").unwrap()));
    }

    #[test]
    fn private_addresses_are_not_public() {
        assert!(!is_public("127.0.0.1".parse().unwrap()));
        assert!(!is_public("::1".parse().unwrap()));
        assert!(!is_public("169.254.169.254".parse().unwrap()));
        assert!(is_public("8.8.8.8".parse().unwrap()));
    }
}
