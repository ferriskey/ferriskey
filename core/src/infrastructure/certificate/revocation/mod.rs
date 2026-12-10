pub mod crl;
pub mod ocsp;
pub mod transport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevocationStatus {
    Good,
    Revoked,
    Unknown,
}
