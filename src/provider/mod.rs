pub(crate) mod generic;
#[macro_use]
mod macros;
mod peertube;
mod twitch;
mod youtube;

use async_trait::async_trait;
use log::debug;
use regex::Regex;
use reqwest::{header::HeaderMap, redirect::Policy, Client, Response, Url};
use rss::extension::itunes::ITunesChannelExtensionBuilder;
use std::{collections::HashSet, net::SocketAddr};
use tokio::net::lookup_host;

use crate::provider::{
    generic::GenericProvider, peertube::PeerTubeProvider, twitch::TwitchProvider,
    youtube::YoutubeProvider,
};

// to add a new provider just add it here (the provider should implement the MediaProvider trait)
generate_static_dispatcher!(
    Provider
    for
    YoutubeProvider,
    TwitchProvider,
    PeerTubeProvider,
    GenericProvider,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProviderKind {
    Youtube,
    Twitch,
    PeerTube,
    Generic,
}

#[async_trait]
pub trait MediaProvider {
    /// Given a channel will generate the full RRS feed
    ///
    /// # Arguments
    ///
    /// * `channel_url` - The URL of channel for wich the rss will be generated.
    async fn generate_rss_feed(&self, channel_url: Url) -> eyre::Result<String>;

    /// Takes an URL and returns the stream URL, this will be passed to ffmpeg to start the
    /// transcoding process
    /// Only run when trancoding, if URL can't be converted to a streamable URL will return an error
    ///
    /// example: https://www.youtube.com/watch?v=UMO52N2vfk0 -> https://googlevideo.com/....
    ///
    /// for some provider conversion might not be needed, in that case just return the input
    ///
    /// # Arguments
    ///
    /// * `media_url` - The original URL found inside the RSS that should be streamed.
    async fn get_stream_url(&self, media_url: &Url) -> eyre::Result<Url>;

    async fn validate_url(&self, url: &Url) -> eyre::Result<()> {
        if !self.matches_url(url) {
            return Err(eyre::eyre!("URL is not in the provider allowlist"));
        }
        generic::validate_public_url(url).await
    }

    fn kind(&self) -> ProviderKind;

    fn matches_url(&self, url: &Url) -> bool {
        self.domain_whitelist_regexes()
            .iter()
            .any(|regex| regex.is_match(url.as_ref()))
    }

    /// Returns the regular expressions that will match all urls offered by the provider.
    /// This are the url associated with the provider
    /// es: for youtube you would need to match
    /// https://youtube\.com, https://youtu\.be, and https://.*\.googlevideo\.com/ (used to host the videos).
    ///
    /// if you need this to be user configurable then you need to create a ENV var, check the GenericProvider
    /// implementation for hints on how to do it
    ///
    /// # IMPORTANT
    /// this list is used to dinamically dispatch the provider, so the regex written here should
    /// never match what is already matched by other providers, if this for some reason is a huge
    /// limitation open an issue with a change request and why you need it to change.
    /// Also be warned missing a match here will cause the server to use the GenericProvider instead
    fn domain_whitelist_regexes(&self) -> Vec<Regex>;
}

pub(crate) async fn safe_get(
    url: Url,
    expected_kind: ProviderKind,
    headers: HeaderMap,
) -> eyre::Result<Response> {
    safe_get_with_hosts(url, expected_kind, headers, None).await
}

pub(crate) async fn safe_get_with_hosts(
    mut url: Url,
    expected_kind: ProviderKind,
    headers: HeaderMap,
    allowed_hosts: Option<&std::collections::HashSet<String>>,
) -> eyre::Result<Response> {
    const MAX_REDIRECTS: usize = 5;

    for redirect_count in 0..=MAX_REDIRECTS {
        let provider = from(&url);
        let host_allowed = allowed_hosts
            .and_then(|hosts| {
                url.host_str()
                    .map(|host| hosts.contains(&host.to_ascii_lowercase()))
            })
            .unwrap_or(false);
        if provider.kind() != expected_kind
            && expected_kind != ProviderKind::Generic
            && !host_allowed
        {
            return Err(eyre::eyre!("URL changed provider during redirect"));
        }
        let addresses = resolve_addresses(&url).await?;
        if expected_kind == ProviderKind::Generic {
            generic::validate_url_with_addresses(&url, &addresses)?;
        } else {
            if !provider.matches_url(&url) && !host_allowed {
                return Err(eyre::eyre!("URL changed provider during redirect"));
            }
            generic::validate_public_addresses(&addresses)?;
        }
        let address = addresses
            .into_iter()
            .next()
            .ok_or_else(|| eyre::eyre!("URL has no resolved addresses"))?;
        let host = url
            .host_str()
            .ok_or_else(|| eyre::eyre!("URL has no host"))?;
        let client = Client::builder()
            .redirect(Policy::none())
            .resolve(host, SocketAddr::new(address.ip(), address.port()))
            .build()?;

        let response = client
            .get(url.clone())
            .headers(headers.clone())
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

        return Ok(response);
    }

    unreachable!("redirect loop always returns or continues within the limit")
}

async fn resolve_addresses(url: &Url) -> eyre::Result<Vec<SocketAddr>> {
    // Resolve once so the validated address can be pinned with Client::resolve.
    // reqwest's default resolver does not expose the address it ultimately uses.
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

/// This is the default rss structure used as a base for all the providers,
pub fn build_default_rss_structure() -> rss::ChannelBuilder {
    let mut feed_builder = rss::ChannelBuilder::default();

    let mut namespaces = std::collections::BTreeMap::new();
    namespaces.insert(
        "rss".to_string(),
        "http://www.itunes.com/dtds/podcast-1.0.dtd".to_string(),
    );
    namespaces.insert(
        "itunes".to_string(),
        "http://www.itunes.com/dtds/podcast-1.0.dtd".to_string(),
    );
    feed_builder.namespaces(namespaces);

    feed_builder.generator(Some("generated by vod2pod-rss".to_string()));

    let mut itunes_section = ITunesChannelExtensionBuilder::default();
    itunes_section.block(Some("yes".to_string())); //this tells podcast players to not index the podcast in their search engines
    feed_builder.itunes_ext(Some(itunes_section.build()));

    feed_builder
}

#[cfg(test)]
mod tests {
    //use super::*;
}
