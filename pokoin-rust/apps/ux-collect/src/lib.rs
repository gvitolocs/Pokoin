//! `pokoin-ux-collect` — one UTC day of raw visitor data, pseudonymised, on disk.
//!
//! Cloudflare's firewall events and request counts for the zone, plus the
//! marketplace tables that carry the journey, are written into `<out>/<day>/`.
//! Every identifying value is replaced by `HMAC-SHA256(salt, value)` before it
//! reaches the file, so one week of data can be studied without holding anyone's
//! address, account id or name. See `run` for the order of work.

pub mod args;
pub mod cf;
pub mod columns;
pub mod csv;
pub mod day;
pub mod dbexport;
pub mod keys;
pub mod out;
pub mod redact;
pub mod run;
pub mod salt;
pub mod scrub;
pub mod summary;
pub mod windows;

pub use run::run;

#[cfg(test)]
mod scratch;
