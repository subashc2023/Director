//! The limit on the requests that work without a login and cost a password hash or test a secret:
//! sign-up, sign-in, a password reset, an invite's lookup and a machine's join
//! (`http::is_limited`). Each client
//! address gets `PER_MINUTE` of them at once and one more every `REFILL` (a token bucket), checked
//! before the body is read. On a server with a public URL the address is the one its proxy saw
//! (`Address::forwarded`); without one, every request comes over loopback from this computer.
//!
//! In memory: a restart forgets every count.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;

use axum::http::HeaderMap;

use crate::poison::exit_on_poison;
// Tokio's, so a test can let time pass on its paused clock.
use tokio::time::Instant;

/// Requests an address may make at once.
pub const PER_MINUTE: u32 = 10;
/// How long an address waits for each request after those: a minute spread over `PER_MINUTE`.
const REFILL: Duration = Duration::from_secs(60 / PER_MINUTE as u64);
/// Addresses tracked at once, about 50 bytes each. Past it, the addresses back to `PER_MINUTE`
/// are forgotten (they are no different from new ones), and when none is, a new address is
/// refused: a flood of addresses fails closed.
const MAX_ADDRESSES: usize = 10_000;

/// Who a request comes from, as far as the limit goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Address {
    /// No public URL: every request comes over loopback, from this computer.
    ThisComputer,
    V4(Ipv4Addr),
    /// An IPv6 client by its /64, the block one subscriber is usually given: by address, one
    /// client would have 2^64 limits.
    V6Block(u64),
    /// Behind the proxy, with no readable `X-Forwarded-For`: such requests share one limit.
    Unknown,
}

impl Address {
    /// The address the proxy in front of the server saw: the rightmost `X-Forwarded-For` entry.
    /// Caddy sets the header to it, and `tailscale serve` overwrites it. Entries to its left, where
    /// a proxy appends, come from the client and could say anything.
    pub fn forwarded(headers: &HeaderMap) -> Self {
        let last = headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .and_then(|value| value.to_str().ok())
            .and_then(|list| list.rsplit(',').next())
            .map(str::trim);
        let ip = last.and_then(|raw| {
            raw.parse::<IpAddr>()
                .or_else(|_| raw.parse::<SocketAddr>().map(|socket| socket.ip()))
                .ok()
        });
        match ip {
            Some(IpAddr::V4(ip)) => Address::V4(ip),
            Some(IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
                Some(ip) => Address::V4(ip),
                None => Address::V6Block((ip.to_bits() >> 64) as u64),
            },
            None => Address::Unknown,
        }
    }
}

/// Each tracked address's count, behind one lock: held for one lookup, and when the table is
/// full, for one pass over it.
#[derive(Default)]
pub struct PublicLimit {
    table: Mutex<Table>,
}

#[derive(Default)]
struct Table {
    buckets: HashMap<Address, Bucket>,
    /// When the full table was last searched for addresses to forget. Searched at most once per
    /// `REFILL`, so a flood of new addresses doesn't search it for each one.
    searched: Option<Instant>,
}

struct Bucket {
    /// Requests left as of `since`.
    left: u32,
    since: Instant,
}

impl Bucket {
    /// Adds the requests that came back since `since`, up to `PER_MINUTE`.
    fn refill(&mut self, now: Instant) {
        let back = now.saturating_duration_since(self.since).as_nanos() / REFILL.as_nanos();
        let back = u32::try_from(back).unwrap_or(u32::MAX).min(PER_MINUTE);
        if back == 0 {
            return;
        }
        self.left = (self.left + back).min(PER_MINUTE);
        // Full banks nothing more; otherwise the time already waited toward the next one counts.
        self.since = if self.left == PER_MINUTE {
            now
        } else {
            self.since + REFILL * back
        };
    }
}

impl PublicLimit {
    /// Counts a request from `address` at `now`. `Err`: refused, with how long until one would
    /// pass.
    pub fn take(&self, address: Address, now: Instant) -> Result<(), Duration> {
        let mut table = self
            .table
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the public limit lock"));
        if !table.buckets.contains_key(&address) && table.buckets.len() >= MAX_ADDRESSES {
            table.make_room(now)?;
        }
        let bucket = table.buckets.entry(address).or_insert(Bucket {
            left: PER_MINUTE,
            since: now,
        });
        bucket.refill(now);
        if bucket.left == 0 {
            // Not full, so less than `REFILL` has passed since `since`.
            return Err(REFILL - now.saturating_duration_since(bucket.since));
        }
        bucket.left -= 1;
        Ok(())
    }
}

impl Table {
    /// Forgets the addresses back to `PER_MINUTE`. `Err` when none is, or the table was searched
    /// less than `REFILL` ago.
    fn make_room(&mut self, now: Instant) -> Result<(), Duration> {
        if self
            .searched
            .is_some_and(|at| now.saturating_duration_since(at) < REFILL)
        {
            return Err(REFILL);
        }
        self.searched = Some(now);
        self.buckets.retain(|_, bucket| {
            bucket.refill(now);
            bucket.left < PER_MINUTE
        });
        if self.buckets.len() >= MAX_ADDRESSES {
            tracing::warn!(
                addresses = MAX_ADDRESSES,
                "every tracked client address is busy: refusing new ones"
            );
            return Err(REFILL);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    const A: Address = Address::V4(Ipv4Addr::new(203, 0, 113, 7));
    const B: Address = Address::V4(Ipv4Addr::new(198, 51, 100, 1));

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    #[test]
    fn an_address_gets_ten_at_once_then_one_every_six_seconds() {
        let limit = PublicLimit::default();
        let t0 = Instant::now();
        for _ in 0..PER_MINUTE {
            assert_eq!(limit.take(A, t0), Ok(()));
        }
        assert_eq!(limit.take(A, t0), Err(REFILL));
        assert_eq!(limit.take(A, t0 + secs(5.5)), Err(secs(0.5)));
        assert_eq!(limit.take(A, t0 + secs(6.0)), Ok(()));
        assert_eq!(limit.take(A, t0 + secs(6.0)), Err(REFILL));
        // Time past a refill counts toward the next: one came back at 12 s, the next is due at 18.
        assert_eq!(limit.take(A, t0 + secs(13.0)), Ok(()));
        assert_eq!(limit.take(A, t0 + secs(13.0)), Err(secs(5.0)));
        // A long rest gives back ten, never more.
        let rested = t0 + secs(3600.0);
        for _ in 0..PER_MINUTE {
            assert_eq!(limit.take(A, rested), Ok(()));
        }
        assert!(limit.take(A, rested).is_err());
        // Each address has its own.
        assert_eq!(limit.take(B, rested), Ok(()));
    }

    #[test]
    fn a_full_table_forgets_rested_addresses_and_otherwise_refuses_new_ones() {
        let limit = PublicLimit::default();
        let t0 = Instant::now();
        let nth = |n: usize| Address::V4(Ipv4Addr::from(u32::try_from(n).unwrap()));
        for n in 0..MAX_ADDRESSES {
            assert_eq!(limit.take(nth(n), t0), Ok(()));
        }
        // Every one has a request out: a new address is refused, a tracked one isn't.
        let new = nth(MAX_ADDRESSES);
        assert_eq!(limit.take(new, t0), Err(REFILL));
        assert_eq!(limit.take(nth(0), t0), Ok(()));
        // Not searched again within `REFILL`.
        assert_eq!(limit.take(new, t0 + secs(5.0)), Err(REFILL));
        // By 6 s each is back to ten but the first (it took two), so all but it are forgotten.
        assert_eq!(limit.take(new, t0 + secs(6.0)), Ok(()));
        let table = limit.table.lock().unwrap();
        assert_eq!(table.buckets.len(), 2);
        assert!(table.buckets.contains_key(&nth(0)) && table.buckets.contains_key(&new));
    }

    #[test]
    fn the_address_is_the_rightmost_forwarded_entry_and_an_ipv6_clients_block() {
        let forwarded = |values: &[&str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append("x-forwarded-for", HeaderValue::from_str(value).unwrap());
            }
            Address::forwarded(&headers)
        };
        assert_eq!(forwarded(&["203.0.113.7"]), A);
        // What the client wrote is to the left of what the proxy saw.
        assert_eq!(forwarded(&["198.51.100.1, 203.0.113.7"]), A);
        assert_eq!(forwarded(&["10.0.0.1", "198.51.100.1 , 203.0.113.7 "]), A);
        assert_eq!(forwarded(&["203.0.113.7:51234"]), A);
        assert_eq!(forwarded(&["::ffff:203.0.113.7"]), A);
        // One /64 is one client; the next /64 is another.
        let block = forwarded(&["2001:db8:1:2::1"]);
        assert_eq!(forwarded(&["2001:db8:1:2:ffff:ffff:ffff:ffff"]), block);
        assert_eq!(forwarded(&["[2001:db8:1:2::9]:443"]), block);
        assert_ne!(forwarded(&["2001:db8:1:3::1"]), block);
        let unreadable: [&[&str]; 5] = [
            &[],
            &[""],
            &["unknown"],
            &["203.0.113.7, "],
            &["203.0.113.7,x"],
        ];
        for values in unreadable {
            assert_eq!(forwarded(values), Address::Unknown, "{values:?}");
        }
    }
}
