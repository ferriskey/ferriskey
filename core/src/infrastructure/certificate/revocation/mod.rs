pub(crate) mod attempts;
pub mod crl;
pub mod ocsp;
pub mod transport;

pub(crate) const CLOCK_SKEW_MINUTES: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevocationStatus {
    Good,
    Revoked,
    Unknown,
}
