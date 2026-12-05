use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, SecondsFormat, Timelike, Utc};
use email_address::{EmailAddress, Options};
use rust_decimal::Decimal;
use serde_json::{Number, Value};
use url::Url;
use uuid::Uuid;

use crate::FieldType;

impl FieldType {
    pub(crate) fn normalize(self, value: &Value) -> Option<Value> {
        match self {
            Self::Boolean => value.as_bool().map(Value::from),
            Self::Float => {
                let number = value.as_f64()?;
                Number::from_f64(if number == 0.0 { 0.0 } else { number }).map(Value::Number)
            }
            _ => self.normalize_text(value.as_str()?).map(Value::from),
        }
    }

    fn normalize_text(self, text: &str) -> Option<String> {
        if text.contains('\0') {
            return None;
        }
        match self {
            Self::Text | Self::Markdown | Self::Choice => Some(text.to_owned()),
            Self::Integer | Self::Duration => Some(text.parse::<i64>().ok()?.to_string()),
            Self::Decimal => Some(Decimal::from_str_exact(text).ok()?.normalize().to_string()),
            Self::Id => Some(Uuid::parse_str(text).ok()?.to_string()),
            Self::Instant => {
                let timestamp = DateTime::parse_from_rfc3339(text).ok()?;
                let nanos = timestamp.timestamp_subsec_nanos();
                if nanos >= 1_000_000_000 || !nanos.is_multiple_of(1_000) {
                    return None;
                }
                Some(
                    timestamp
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::AutoSi, true),
                )
            }
            Self::Date => Some(parse_date(text)?.to_string()),
            Self::Time => Some(parse_time(text)?.to_string()),
            Self::LocalDatetime => {
                let (date, time) = text.split_once('T')?;
                Some(format!("{}T{}", parse_date(date)?, parse_time(time)?))
            }
            Self::Color => {
                let hex = text.strip_prefix('#')?;
                (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
                    .then(|| text.to_ascii_uppercase())
            }
            Self::Url => parse_web_url(text).map(|url| url.to_string()),
            Self::Email => {
                let options = Options::default()
                    .without_display_text()
                    .without_domain_literal()
                    .with_minimum_sub_domains(2);
                if text.chars().any(char::is_control) || text.trim() != text {
                    return None;
                }
                EmailAddress::parse_with_options(text, options).ok()?;
                Some(text.to_owned())
            }
            Self::Phone => {
                let digits = text.strip_prefix('+')?;
                ((2..=15).contains(&digits.len())
                    && !digits.starts_with('0')
                    && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.to_owned())
            }
            Self::TimeZone => Some(text.parse::<chrono_tz::Tz>().ok()?.name().to_owned()),
            Self::Boolean | Self::Float | Self::Object | Self::List | Self::RecordRef => None,
        }
    }
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    let date = text.parse::<NaiveDate>().ok()?;
    ((1..=9999).contains(&date.year()) && date.to_string() == text).then_some(date)
}

fn parse_time(text: &str) -> Option<NaiveTime> {
    let integral = text.get(..8)?;
    let fraction = &text[8..];
    if !fraction.is_empty()
        && !fraction.strip_prefix('.').is_some_and(|digits| {
            (1..=6).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
    let time = text.parse::<NaiveTime>().ok()?;
    (time.nanosecond() < 1_000_000_000 && time.format("%H:%M:%S").to_string() == integral)
        .then_some(time)
}

fn parse_web_url(text: &str) -> Option<Url> {
    let (scheme, _) = text.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (url.has_host() && url.username().is_empty() && url.password().is_none()).then_some(url)
}
