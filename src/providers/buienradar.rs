//! The Buienradar data provider.
//!
//! For more information about Buienradar, see: <https://www.buienradar.nl/overbuienradar/contact>
//! and <https://www.buienradar.nl/overbuienradar/gratis-weerdata>.

use cached::macros::cached;
use csv::ReaderBuilder;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use reqwest::Url;
use rocket::serde::{Deserialize, Serialize};
use rocket::trace::info;

use crate::maps::MapsHandle;
use crate::position::Position;
use crate::{Error, Metric, Result};

/// The base URL for the Buienradar API.
const BUIENRADAR_BASE_URL: &str = "https://gpsgadget.buienradar.nl/data/raintext";

/// The Buienradar pollen/UV index map sample.
pub(crate) type Sample = crate::maps::Sample;

/// A row in the precipitation text output.
///
/// This is an intermediate type used to represent rows of the output.
#[derive(Debug, Deserialize)]
#[serde(crate = "rocket::serde")]
struct Row {
    /// The precipitation value in the range `0..=255`.
    value: u16,

    /// The time in the `HH:MM` format.
    time: String,
}

/// The Buienradar API precipitation data item.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(crate = "rocket::serde", try_from = "Row")]
pub(crate) struct Item {
    /// The time(stamp) of the forecast.
    #[serde(with = "jiff::fmt::serde::timestamp::second::required")]
    pub(crate) time: Timestamp,

    /// The forecasted value.
    ///
    /// Its unit is mm/h.
    pub(crate) value: f32,
}

impl Item {
    #[cfg(test)]
    pub(crate) fn new(time: Timestamp, value: f32) -> Self {
        Self { time, value }
    }
}

impl TryFrom<Row> for Item {
    type Error = jiff::Error;

    fn try_from(row: Row) -> Result<Self, Self::Error> {
        let time = parse_time(&row.time)?;
        let value = convert_value(row.value);

        Ok(Item { time, value })
    }
}

/// Parses a time string to date/time in the UTC time zone.
///
/// The provided time has the format `HH:MM` and is considered to be in the Europe/Amsterdam
/// time zone.
fn parse_time(t: &str) -> Result<Timestamp, jiff::Error> {
    // First, get the current date in the Europe/Amsterdam time zone.
    let tz = TimeZone::get("Europe/Amsterdam")?;
    let today = Timestamp::now().to_zoned_datetime(tz).date();
    // Then, parse the time and interpret it relative to "today".
    let ctime = Time::strptime("%H:%M", t)?;
    let cdtime = today.to_datetime(ctime);
    // Finally, interpret the civil date/time in the Europe/Amsterdam time zone and convert it to
    // the UTC time zone.
    let tz = TimeZone::get("Europe/Amsterdam")?;
    let ldtime = cdtime.to_zoned_datetime(tz)?;
    let time = ldtime.timestamp();

    Ok(time)
}

/// Converts a precipitation value into an precipitation intensity value in mm/h.
///
/// For the conversion formula, see: <https://www.buienradar.nl/overbuienradar/gratis-weerdata>.
fn convert_value(v: u16) -> f32 {
    let base: f32 = 10.0;
    let value = base.powf((v as f32 - 109.0) / 32.0);

    (value * 10.0).round() / 10.0
}

/// Fix the timestamps of the items either before or after the day boundary with respect to now.
///
/// If in the Europe/Amsterdam time zone it is still before 0:00, all timestamps after 0:00 need to
/// be bumped up with a day. If it is already after 0:00, all timestamps before 0:00 need to be
/// bumped back with a day.
fn fix_items_day_boundary(items: Vec<Item>, now: Timestamp) -> Vec<Item> {
    // Use noon on the same day as "now" as a comparison moment.
    let tz =
        TimeZone::get("Europe/Amsterdam").expect("Could not resolve time zone Europe/Amsterdam");
    let noon = now
        .to_zoned_datetime(tz)
        .with()
        .hour(12)
        .minute(0)
        .second(0)
        .subsec_nanosecond(0)
        .build()
        .expect("Invalid date: input date is invalid or not unambiguous")
        .timestamp();

    if now < noon {
        // It is still before noon, so bump timestamps after noon a day back.
        items
            .into_iter()
            .map(|mut item| {
                if item.time > noon {
                    item.time -= SignedDuration::from_hours(24)
                }
                item
            })
            .collect()
    } else {
        // It is already after noon, so bump the timestamps before noon a day forward.
        items
            .into_iter()
            .map(|mut item| {
                if item.time < noon {
                    item.time += SignedDuration::from_hours(24)
                }
                item
            })
            .collect()
    }
}

/// Retrieves the Buienradar forecasted precipitation items for the provided position.
///
/// If the result is [`Ok`] it will be cached for 5 minutes for the the given position.
#[cached(ttl_secs = 300)]
async fn get_precipitation(position: Position) -> Result<Vec<Item>> {
    let mut url = Url::parse(BUIENRADAR_BASE_URL).unwrap();
    url.query_pairs_mut()
        .append_pair("lat", &position.lat_as_str(2))
        .append_pair("lon", &position.lon_as_str(2));

    info!("▶️  Retrieving Buienradar data from: {url}");
    let response = reqwest::get(url).await?;
    let output = response.error_for_status()?.text().await?;

    let mut rdr = ReaderBuilder::new()
        .has_headers(false)
        .delimiter(b'|')
        .from_reader(output.as_bytes());
    let items: Vec<Item> = rdr.deserialize().collect::<Result<_, _>>()?;

    // Check if the first item stamp is (timewise) later than the last item stamp.
    // In this case `parse_time` interpreted e.g. 23:00 and later 0:30 in the same day and some
    // time stamps need to be fixed.
    if items
        .first()
        .zip(items.last())
        .map(|(it1, it2)| it1.time > it2.time)
        == Some(true)
    {
        let now = Timestamp::now();

        Ok(fix_items_day_boundary(items, now))
    } else {
        Ok(items)
    }
}

/// Retrieves the Buienradar forecasted pollen samples for the provided position.
///
/// If the result is [`Ok`] if will be cached for 1 hour for the given position.
#[cached(key = "Position", convert = r#"{ position }"#, ttl_secs = 3_600)]
async fn get_pollen(position: Position, maps_handle: &MapsHandle) -> Result<Vec<Sample>> {
    maps_handle
        .lock()
        .expect("Maps handle mutex was poisoned")
        .pollen_samples(position)
        .map_err(Into::into)
}

/// Retrieves the Buienradar forecasted UV index samples for the provided position.
///
/// If the result is [`Ok`] if will be cached for 1 day for the given position.
#[cached(key = "Position", convert = r#"{ position }"#, ttl_secs = 86_400)]
async fn get_uvi(position: Position, maps_handle: &MapsHandle) -> Result<Vec<Sample>> {
    maps_handle
        .lock()
        .expect("Maps handle mutex was poisoned")
        .uvi_samples(position)
        .map_err(Into::into)
}

/// Retrieves the Buienradar forecasted map samples for the provided position.
///
/// It only supports the following metric:
/// * [`Metric::Pollen`]
/// * [`Metric::UVI`]
pub(crate) async fn get_samples(
    position: Position,
    metric: Metric,
    maps_handle: &MapsHandle,
) -> Result<Vec<Sample>> {
    match metric {
        Metric::Pollen => get_pollen(position, maps_handle).await,
        Metric::UVI => get_uvi(position, maps_handle).await,
        _ => Err(Error::UnsupportedMetric(metric)),
    }
}

/// Retrieves the Buienradar forecasted items for the provided position.
///
/// It only supports the following metric:
/// * [`Metric::Precipitation`]
///
pub(crate) async fn get_items(position: Position, metric: Metric) -> Result<Vec<Item>> {
    match metric {
        Metric::Precipitation => get_precipitation(position).await,
        _ => Err(Error::UnsupportedMetric(metric)),
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;

    use super::*;

    #[test]
    fn fix_items_day_boundary() {
        let t_0 = date(2024, 1, 10)
            .at(22, 0, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap();
        let t_1 = date(2024, 1, 10)
            .at(23, 0, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap();
        let t_2 = date(2024, 1, 10)
            .at(2, 0, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap();

        // The first and last item are on the same day as now (at 21:55).
        let now = date(2024, 1, 10)
            .at(21, 55, 0, 0)
            .in_tz("Europe/Amsterdam")
            .unwrap();
        let items = Vec::from([
            Item::new(t_0.timestamp(), 2.9),
            /* Items in between do not matter */
            Item::new(t_1.timestamp(), 3.0),
        ]);
        assert_eq!(
            super::fix_items_day_boundary(items, now.timestamp()),
            Vec::from([
                Item::new(t_0.timestamp(), 2.9),
                Item::new(t_1.timestamp(), 3.0)
            ])
        );

        // The last item is on the next day (2024-1-11) with respect to now (at 21:55).
        let now = date(2024, 1, 10)
            .at(21, 55, 0, 0)
            .in_tz("Europe/Amsterdam")
            .unwrap();
        let items = Vec::from([
            Item::new(t_0.timestamp(), 2.9),
            /* Items in between do not matter */
            Item::new(t_2.timestamp(), 3.0),
        ]);
        assert_eq!(
            super::fix_items_day_boundary(items, now.timestamp()),
            Vec::from([
                Item::new(t_0.timestamp(), 2.9),
                Item::new(t_2.with().day(11).build().unwrap().timestamp(), 3.0)
            ])
        );

        // The first item is on the previous day (2024-1-9) with respect to now (at 1:55).
        let now = date(2024, 1, 10)
            .at(1, 55, 0, 0)
            .in_tz("Europe/Amsterdam")
            .unwrap();
        let items = Vec::from([
            Item::new(t_0.timestamp(), 2.9),
            /* Items in between do not matter */
            Item::new(t_2.timestamp(), 3.0),
        ]);
        assert_eq!(
            super::fix_items_day_boundary(items, now.timestamp()),
            Vec::from([
                Item::new(t_0.with().day(9).build().unwrap().timestamp(), 2.9),
                Item::new(t_2.timestamp(), 3.0)
            ])
        );
    }
}
