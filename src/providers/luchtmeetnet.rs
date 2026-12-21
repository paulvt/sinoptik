//! The Luchtmeetnet open data provider.
//!
//! For more information about Luchtmeetnet, see: <https://www.luchtmeetnet.nl/contact>.

use cached::macros::cached;
use jiff::{SignedDuration, Timestamp};
use reqwest::Url;
use rocket::serde::{Deserialize, Serialize};
use rocket::trace::info;

use crate::position::Position;
use crate::{Error, Metric, Result};

/// The base URL for the Luchtmeetnet API.
const LUCHTMEETNET_BASE_URL: &str = "https://api.luchtmeetnet.nl/open_api/concentrations";

/// The Luchtmeetnet API data container.
///
/// This is only used temporarily during deserialization.
#[derive(Debug, Deserialize)]
#[serde(crate = "rocket::serde")]
struct Container {
    data: Vec<Item>,
}

/// The Luchtmeetnet API data item.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(crate = "rocket::serde")]
pub(crate) struct Item {
    /// The time(stamp) of the forecast.
    #[serde(
        rename(deserialize = "timestamp_measured"),
        serialize_with = "jiff::fmt::serde::timestamp::second::required::serialize",
        deserialize_with = "deserialize_rfc3339"
    )]
    pub(crate) time: Timestamp,

    /// The forecasted value.
    ///
    /// The unit depends on the selected [metric](Metric).
    pub(crate) value: f32,
}

fn deserialize_rfc3339<'de, D>(deserializer: D) -> Result<Timestamp, D::Error>
where
    D: rocket::serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    value.parse().map_err(rocket::serde::de::Error::custom)
}

impl Item {
    #[cfg(test)]
    pub(crate) fn new(time: Timestamp, value: f32) -> Self {
        Self { time, value }
    }
}

/// Retrieves the Luchtmeetnet forecasted items for the provided position and metric.
///
/// It supports the following metrics:
/// * [`Metric::AQI`]
/// * [`Metric::NO2`]
/// * [`Metric::O3`]
/// * [`Metric::PM10`]
#[cached(ttl_secs = 1800)]
pub(crate) async fn get(position: Position, metric: Metric) -> Result<Vec<Item>> {
    let formula = match metric {
        Metric::AQI => "lki",
        Metric::NO2 => "no2",
        Metric::O3 => "o3",
        Metric::PM10 => "pm10",
        _ => return Err(Error::UnsupportedMetric(metric)),
    };
    let mut url = Url::parse(LUCHTMEETNET_BASE_URL).unwrap();
    url.query_pairs_mut()
        .append_pair("formula", formula)
        .append_pair("latitude", &position.lat_as_str(5))
        .append_pair("longitude", &position.lon_as_str(5));

    info!("▶️  Retrieving Luchtmeetnet data from: {url}");
    let response = reqwest::get(url).await?;
    let root: Container = response.error_for_status()?.json().await?;

    // Filter items that are older than one hour before now. They seem to occur sometimes?
    let too_old = Timestamp::now() - SignedDuration::from_hours(1);
    let items = root
        .data
        .into_iter()
        .filter(|item| item.time > too_old)
        .collect();

    Ok(items)
}
