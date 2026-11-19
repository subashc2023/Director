//! Money as integer nanodollars. Amounts that arrive as JSON doubles are converted once, at the
//! edge; everything after that is integer arithmetic.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use ts_rs::TS;

/// US dollars as integer nanodollars (1e-9 USD). Exact, and always within
/// `±UsdNanos::MAX_ABS_USD`, so it stays exact as a JavaScript number (2^53 nanodollars is
/// about $9,007,199) when the UI reads it from JSON. Serializes as a bare integer, and is read
/// back from one (a budget the UI sends).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, TS)]
#[ts(export)]
pub struct UsdNanos(i64);

/// An integer outside `±MAX_ABS_USD`, or anything but an integer, is refused.
impl<'de> Deserialize<'de> for UsdNanos {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let nanos = i64::deserialize(deserializer)?;
        Self::from_nanos(nanos).map_err(serde::de::Error::custom)
    }
}

const NANOS_PER_USD: i64 = 1_000_000_000;

impl UsdNanos {
    pub const ZERO: Self = Self(0);
    /// The largest magnitude any `UsdNanos` holds, in dollars.
    pub const MAX_ABS_USD: i64 = 9_000_000;
    const MAX_ABS_NANOS: i64 = Self::MAX_ABS_USD * NANOS_PER_USD;

    /// `nanos` nanodollars. Errors beyond `±MAX_ABS_USD`.
    pub fn from_nanos(nanos: i64) -> Result<Self, MoneyError> {
        if nanos.unsigned_abs() > Self::MAX_ABS_NANOS.unsigned_abs() {
            return Err(MoneyError(format!("{nanos} nanodollars")));
        }
        Ok(Self(nanos))
    }

    /// The nearest nanodollar to `usd`, an amount that arrived as a JSON double.
    /// Errors on NaN, infinity and magnitudes beyond `±MAX_ABS_USD`.
    pub fn from_usd(usd: f64) -> Result<Self, MoneyError> {
        if !usd.is_finite() || usd.abs() > Self::MAX_ABS_USD as f64 {
            return Err(MoneyError(format!("${usd}")));
        }
        // In range, |usd * 1e9| <= 9e15 < 2^53, so the product and the cast are exact after
        // rounding.
        Ok(Self((usd * NANOS_PER_USD as f64).round() as i64))
    }

    pub fn nanos(self) -> i64 {
        self.0
    }

    /// `None` when the sum leaves the representable range.
    pub fn checked_add(self, other: Self) -> Option<Self> {
        Self::from_nanos(self.0.checked_add(other.0)?).ok()
    }

    /// `None` when the difference leaves the representable range.
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        Self::from_nanos(self.0.checked_sub(other.0)?).ok()
    }
}

/// `nanos` read from a database column (number 0 of the row), which this build only writes in
/// range.
pub fn money_from_nanos(nanos: i64) -> rusqlite::Result<UsdNanos> {
    UsdNanos::from_nanos(nanos)
        .map_err(|err| crate::db::column_error(0, rusqlite::types::Type::Integer, err))
}

/// Exact dollars, without a unit, with at least two decimals: `12.50`, `0.000042`, `-3.25`.
impl fmt::Display for UsdNanos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let nanos = self.0.unsigned_abs();
        let per_usd = NANOS_PER_USD.unsigned_abs();
        let fraction = format!("{:09}", nanos % per_usd);
        let fraction = fraction.trim_end_matches('0');
        write!(f, "{sign}{}.{fraction:0<2}", nanos / per_usd)
    }
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PeriodSpend {
    pub today: UsdNanos,
    pub this_week: UsdNanos,
    pub this_month: UsdNanos,
    pub all_time: UsdNanos,
}

/// An amount `UsdNanos` can't hold: not a number, infinite, or beyond `±MAX_ABS_USD`.
#[derive(Debug, PartialEq)]
pub struct MoneyError(String);

impl fmt::Display for MoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "amount {} is outside ±${} or not a number",
            self.0,
            UsdNanos::MAX_ABS_USD
        )
    }
}

impl std::error::Error for MoneyError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dollars_round_to_the_nearest_nanodollar() {
        assert_eq!(UsdNanos::from_usd(0.0).unwrap().nanos(), 0);
        assert_eq!(UsdNanos::from_usd(0.1).unwrap().nanos(), 100_000_000);
        assert_eq!(UsdNanos::from_usd(25.5).unwrap().nanos(), 25_500_000_000);
        assert_eq!(UsdNanos::from_usd(-3.25).unwrap().nanos(), -3_250_000_000);
        assert_eq!(UsdNanos::from_usd(0.000_000_000_6).unwrap().nanos(), 1);
        assert_eq!(UsdNanos::from_usd(0.000_000_000_4).unwrap().nanos(), 0);
    }

    #[test]
    fn the_ceiling_is_inclusive_and_nothing_beyond_it_is_accepted() {
        let max = UsdNanos::MAX_ABS_USD as f64;
        assert_eq!(
            UsdNanos::from_usd(max).unwrap().nanos(),
            9_000_000_000_000_000
        );
        assert_eq!(
            UsdNanos::from_usd(-max).unwrap().nanos(),
            -9_000_000_000_000_000
        );
        for usd in [
            max + 0.01,
            -max - 0.01,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert!(UsdNanos::from_usd(usd).is_err(), "{usd}");
        }
        assert!(UsdNanos::from_nanos(9_000_000_000_000_000).is_ok());
        assert!(UsdNanos::from_nanos(9_000_000_000_000_001).is_err());
        assert!(UsdNanos::from_nanos(i64::MIN).is_err());
    }

    #[test]
    fn arithmetic_is_exact_and_stays_in_range() {
        let tenth = UsdNanos::from_usd(0.1).unwrap();
        let mut sum = UsdNanos::ZERO;
        for _ in 0..10 {
            sum = sum.checked_add(tenth).unwrap();
        }
        assert_eq!(sum, UsdNanos::from_usd(1.0).unwrap());
        assert_eq!(
            sum.checked_sub(tenth).unwrap(),
            UsdNanos::from_usd(0.9).unwrap()
        );

        let max = UsdNanos::from_nanos(UsdNanos::MAX_ABS_NANOS).unwrap();
        let one = UsdNanos::from_nanos(1).unwrap();
        assert_eq!(max.checked_add(one), None);
        assert_eq!(
            UsdNanos::from_nanos(-UsdNanos::MAX_ABS_NANOS)
                .unwrap()
                .checked_sub(one),
            None
        );
    }

    #[test]
    fn displays_exact_dollars_with_at_least_two_decimals() {
        let shown = |usd: f64| UsdNanos::from_usd(usd).unwrap().to_string();
        assert_eq!(shown(0.0), "0.00");
        assert_eq!(shown(1.5), "1.50");
        assert_eq!(shown(12.345), "12.345");
        assert_eq!(shown(0.000_042), "0.000042");
        assert_eq!(shown(-3.25), "-3.25");
        assert_eq!(shown(-0.000_000_001), "-0.000000001");
        assert_eq!(shown(9_000_000.0), "9000000.00");
    }

    #[test]
    fn serializes_as_a_bare_integer() {
        let json = serde_json::to_string(&UsdNanos::from_usd(1.5).unwrap()).unwrap();
        assert_eq!(json, "1500000000");
    }

    #[test]
    fn reads_back_a_bare_integer_within_the_ceiling() {
        let read = |json: &str| serde_json::from_str::<UsdNanos>(json);
        assert_eq!(
            read("1500000000").unwrap(),
            UsdNanos::from_usd(1.5).unwrap()
        );
        assert_eq!(read("-1").unwrap().nanos(), -1);
        for bad in ["9000000000000001", "1.5", "\"1\"", "null"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }
}
