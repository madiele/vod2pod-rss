use configs::{conf, Conf, ConfName};

pub mod configs;
pub mod media_proxy;
pub mod provider;
pub mod rss_transcodizer;
pub mod server;
pub mod transcoder;

pub async fn get_redis_client() -> Result<redis::aio::MultiplexedConnection, eyre::Error> {
    let redis_url = conf().get(ConfName::RedisUrl)?;
    let client = redis::Client::open(redis_url)?;
    let con = client.get_multiplexed_async_connection().await?;
    Ok(con)
}

