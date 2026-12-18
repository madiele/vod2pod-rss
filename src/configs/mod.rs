use log::warn;
use serde::Serialize;

pub fn conf() -> impl Conf {
    EnvConf {}
}

pub trait Conf {
    fn get(&self, key: ConfName) -> eyre::Result<String>;
}

pub enum ConfName {
    RedisAddress,
    RedisPort,
    RedisPassword,
    RedisUrl,
    Mp3Bitrate,
    YoutubeApiKey,
    YoutubeMaxResults,
    TwitchClientId,
    TwitchSecretKey,
    TranscodingEnabled,
    SubfolderPath,
    ValidUrlDomains,
    ValidUrlTargets,
    AudioCodec,
    PeerTubeValidHosts,
    YoutubeYtDlpExtraArgs,
    CacheTTL,
    FfmpegTimeoutSeconds,
    Host,
    Port,
}

struct EnvConf {}

impl Conf for EnvConf {
    fn get(&self, key: ConfName) -> eyre::Result<String> {
        match key {
            ConfName::RedisAddress => {
                Ok(std::env::var("REDIS_ADDRESS").unwrap_or_else(|_| "localhost".to_string()))
            }
            ConfName::RedisPort => {
                Ok(std::env::var("REDIS_PORT").unwrap_or_else(|_| "6379".to_string()))
            }
            ConfName::RedisPassword => Ok(std::env::var("REDIS_PASSWORD").unwrap_or_default()),
            ConfName::RedisUrl => {
                let redis_address = conf().get(ConfName::RedisAddress)?;
                let redis_port = conf().get(ConfName::RedisPort)?;
                let redis_password = conf().get(ConfName::RedisPassword)?;
                build_redis_url(&redis_address, &redis_port, &redis_password)
            }
            ConfName::Mp3Bitrate => {
                Ok(std::env::var("MP3_BITRATE").unwrap_or_else(|_| "192".to_string()))
            }
            ConfName::TwitchClientId => std::env::var("TWITCH_CLIENT_ID")
                .map_err(|e| eyre::eyre!(e))
                .and_then(|s| {
                    if s.is_empty() {
                        Err(eyre::eyre!("no TwitchClientId api key"))
                    } else {
                        Ok(s)
                    }
                }),
            ConfName::TwitchSecretKey => std::env::var("TWITCH_SECRET")
                .map_err(|e| eyre::eyre!(e))
                .and_then(|s| {
                    if s.is_empty() {
                        Err(eyre::eyre!("no TwitchSecretKey api key"))
                    } else {
                        Ok(s)
                    }
                }),
            ConfName::YoutubeApiKey => std::env::var("YT_API_KEY")
                .map_err(|e| eyre::eyre!(e))
                .and_then(|s| {
                    if s.is_empty() {
                        Err(eyre::eyre!("no youtube api key"))
                    } else {
                        Ok(s)
                    }
                }),
            ConfName::TranscodingEnabled => {
                Ok(std::env::var("TRANSCODE").unwrap_or_else(|_| "False".to_string()))
            }
            ConfName::SubfolderPath => {
                let mut folder = std::env::var("SUBFOLDER").unwrap_or("".to_string());
                if !folder.starts_with('/') {
                    folder.insert(0, '/');
                }
                while folder.ends_with('/') {
                    folder.pop();
                }
                Ok(folder)
            }
            ConfName::ValidUrlDomains => {
                Ok(std::env::var("VALID_URL_DOMAINS").unwrap_or_else(|_| "".to_string()))
            }
            ConfName::ValidUrlTargets => {
                Ok(std::env::var("VALID_URL_TARGETS").unwrap_or_else(|_| "".to_string()))
            }
            ConfName::AudioCodec => Ok(std::env::var("AUDIO_CODEC")
                .map(|c| match c.as_str() {
                    "MP3" => c,
                    "OPUS" => c,
                    "OGG" => "OGG_VORBIS".to_string(),
                    "VORBIS" => "OGG_VORBIS".to_string(),
                    "OGG_VORBIS" => c,
                    _ => {
                        warn!("Unrecognized codec \"{c}\". Defaulting to MP3.");
                        "MP3".to_string()
                    }
                })
                .unwrap_or_else(|_| "MP3".to_string())),
            ConfName::PeerTubeValidHosts => {
                Ok(std::env::var("PEERTUBE_VALID_DOMAINS").unwrap_or_else(|_| "".to_string()))
            }
            ConfName::YoutubeMaxResults => {
                Ok(std::env::var("YOUTUBE_MAX_RESULTS").unwrap_or_else(|_| "300".to_string()))
            }
            ConfName::YoutubeYtDlpExtraArgs => {
                Ok(std::env::var("YOUTUBE_YT_DLP_GET_URL_EXTRA_ARGS")
                    .unwrap_or_else(|_| "[]".to_string()))
            }
            ConfName::CacheTTL => {
                Ok(std::env::var("CACHE_TTL").unwrap_or_else(|_| "600".to_string()))
            }
            ConfName::FfmpegTimeoutSeconds => {
                Ok(std::env::var("FFMPEG_TIMEOUT_SECONDS").unwrap_or_else(|_| "300".to_string()))
            }
            ConfName::Host => {
                Ok(std::env::var("VOD2POD_RSS_HOST").unwrap_or_else(|_| "0.0.0.0".to_string()))
            }
            ConfName::Port => {
                Ok(std::env::var("VOD2POD_RSS_PORT").unwrap_or_else(|_| "8080".to_string()))
            }
        }
    }
}

#[derive(Serialize, Clone, Copy)]
pub enum AudioCodec {
    MP3,
    Opus,
    OGGVorbis,
}

impl AudioCodec {
    pub fn get_ffmpeg_codec_str(&self) -> &'static str {
        match self {
            AudioCodec::MP3 => "libmp3lame",
            AudioCodec::Opus => {
                warn!("seeking is not supported with OPUS codec  ");
                "libopus"
            }
            AudioCodec::OGGVorbis => {
                warn!("seeking is not supported with OGG_VORBIS codec ... ");
                "libvorbis"
            }
        }
    }

    pub fn get_extension_str(&self) -> &'static str {
        match self {
            AudioCodec::MP3 => "mp3",
            AudioCodec::Opus => "webm",
            AudioCodec::OGGVorbis => "webm",
        }
    }

    pub fn get_mime_type_str(&self) -> &'static str {
        match self {
            AudioCodec::MP3 => "audio/mpeg",
            AudioCodec::Opus => "audio/webm",
            AudioCodec::OGGVorbis => "audio/webm",
        }
    }
}

impl From<String> for AudioCodec {
    fn from(value: String) -> Self {
        match value.as_str() {
            "MP3" => AudioCodec::MP3,
            "OPUS" => AudioCodec::Opus,
            "OGG_VORBIS" => AudioCodec::OGGVorbis,
            _ => AudioCodec::MP3,
        }
    }
}

impl Default for AudioCodec {
    fn default() -> Self {
        Self::MP3
    }
}

fn build_redis_url(address: &str, port: &str, password: &str) -> eyre::Result<String> {
    let mut url = url::Url::parse(&format!("redis://{address}:{port}/"))?;
    if !password.is_empty() {
        // `Url::set_password` leaves `%` untouched, but the Redis URL parser
        // percent-decodes userinfo. Escape literal percent signs so a password
        // such as `p%40ss` is not decoded to `p@ss`.
        let encoded_password = password.replace('%', "%25");
        url.set_password(Some(&encoded_password))
            .map_err(|_| eyre::eyre!("could not add the Redis password to the connection URL"))?;
    }
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::build_redis_url;
    use redis::IntoConnectionInfo;

    #[test]
    fn redis_url_without_password() {
        assert_eq!(
            build_redis_url("redis", "6379", "").unwrap(),
            "redis://redis:6379/"
        );
    }

    #[test]
    fn redis_url_with_password() {
        assert_eq!(
            build_redis_url("redis", "6379", "secret").unwrap(),
            "redis://:secret@redis:6379/"
        );
    }

    #[test]
    fn redis_url_encodes_special_characters_in_password() {
        let url = build_redis_url("redis", "6379", "p@ss:word/with?chars").unwrap();
        assert_eq!(url, "redis://:p%40ss%3Aword%2Fwith%3Fchars@redis:6379/");
    }

    #[test]
    fn redis_url_preserves_literal_percent_in_password() {
        let url = build_redis_url("redis", "6379", "p%40ss").unwrap();
        assert_eq!(url, "redis://:p%2540ss@redis:6379/");

        let connection_info = url
            .parse::<url::Url>()
            .unwrap()
            .into_connection_info()
            .unwrap();
        assert_eq!(connection_info.redis_settings().password(), Some("p%40ss"));
    }
}
