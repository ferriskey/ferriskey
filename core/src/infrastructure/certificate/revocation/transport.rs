use std::net::SocketAddr;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Client, Response, StatusCode, redirect};
use thiserror::Error;
use tokio::net::lookup_host;
use tokio::time::timeout;
use url::{Host, Url};

use crate::domain::webhook::endpoint::{PrivateEndpoints, is_forbidden_address};

const DEADLINE: Duration = Duration::from_secs(10);
const TOO_SLOW: TransportError = TransportError("the source did not answer in time");
const USER_AGENT: &str = concat!("FerrisKey/", env!("CARGO_PKG_VERSION"));
const OCSP_REQUEST: &str = "application/ocsp-request";
const OCSP_RESPONSE: &str = "application/ocsp-response";
const CRL: &str = "application/pkix-crl";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the revocation source could not be read: {0}")]
pub struct TransportError(pub &'static str);

pub trait RevocationTransport: Send + Sync {
    fn get(
        &self,
        url: &str,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<u8>, TransportError>> + Send;

    fn post(
        &self,
        url: &str,
        body: Vec<u8>,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<u8>, TransportError>> + Send;
}

#[derive(Debug, Clone)]
pub struct ReqwestRevocationTransport {
    private_endpoints: PrivateEndpoints,
}

impl ReqwestRevocationTransport {
    pub fn new(private_endpoints: PrivateEndpoints) -> Self {
        Self { private_endpoints }
    }

    async fn pinned_client(&self, raw_url: &str) -> Result<(Client, Url), TransportError> {
        let url = Url::parse(raw_url).map_err(|_| TransportError("the url is not a url"))?;
        if !matches!(url.scheme(), "https" | "http") {
            return Err(TransportError("the url is not http(s)"));
        }
        let port = url
            .port_or_known_default()
            .ok_or(TransportError("the url has no port"))?;

        let (name, resolved): (Option<&str>, Vec<SocketAddr>) = match url.host() {
            Some(Host::Domain(domain)) => (
                Some(domain),
                lookup_host((domain, port))
                    .await
                    .map_err(|_| TransportError("the host did not resolve"))?
                    .collect(),
            ),
            Some(Host::Ipv4(address)) => (None, vec![SocketAddr::new(address.into(), port)]),
            Some(Host::Ipv6(address)) => (None, vec![SocketAddr::new(address.into(), port)]),
            None => return Err(TransportError("the url has no host")),
        };

        let addresses: Vec<SocketAddr> = resolved
            .into_iter()
            .filter(|address| !is_forbidden_address(address.ip(), self.private_endpoints))
            .collect();
        if addresses.is_empty() {
            return Err(TransportError("the host resolves to a forbidden address"));
        }

        let builder = Client::builder()
            .no_proxy()
            .user_agent(USER_AGENT)
            .redirect(redirect::Policy::none());
        let client = match name {
            Some(name) => builder.resolve_to_addrs(name, &addresses),
            None => builder,
        }
        .build()
        .map_err(|_| TransportError("the http client could not be built"))?;

        Ok((client, url))
    }
}

async fn bounded_body(mut response: Response, limit: usize) -> Result<Vec<u8>, TransportError> {
    if response.status() != StatusCode::OK {
        return Err(TransportError("the response was not a 200"));
    }

    let declared_length = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared_length.is_some_and(|length| length > limit) {
        return Err(TransportError("the response is too large"));
    }

    let mut body = Vec::with_capacity(declared_length.unwrap_or(0));
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| TransportError("the body could not be read"))?
    {
        if body.len() + chunk.len() > limit {
            return Err(TransportError("the response is too large"));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

async fn within_deadline<F>(fetch: F) -> Result<Vec<u8>, TransportError>
where
    F: Future<Output = Result<Vec<u8>, TransportError>>,
{
    timeout(DEADLINE, fetch).await.unwrap_or(Err(TOO_SLOW))
}

impl RevocationTransport for ReqwestRevocationTransport {
    async fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, TransportError> {
        within_deadline(async {
            let (client, url) = self.pinned_client(url).await?;
            let response = client
                .get(url)
                .header(ACCEPT, CRL)
                .send()
                .await
                .map_err(|_| TransportError("the request failed"))?;

            bounded_body(response, limit).await
        })
        .await
    }

    async fn post(
        &self,
        url: &str,
        body: Vec<u8>,
        limit: usize,
    ) -> Result<Vec<u8>, TransportError> {
        within_deadline(async {
            let (client, url) = self.pinned_client(url).await?;
            let response = client
                .post(url)
                .header(CONTENT_TYPE, OCSP_REQUEST)
                .header(ACCEPT, OCSP_RESPONSE)
                .body(body)
                .send()
                .await
                .map_err(|_| TransportError("the request failed"))?;

            bounded_body(response, limit).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORBIDDEN: TransportError = TransportError("the host resolves to a forbidden address");

    #[tokio::test(start_paused = true)]
    async fn a_source_that_never_answers_is_given_up_after_ten_seconds() {
        let started = tokio::time::Instant::now();

        assert_eq!(within_deadline(std::future::pending()).await, Err(TOO_SLOW));
        assert_eq!(started.elapsed(), Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn a_source_that_answers_in_time_is_read() {
        let answer = async {
            tokio::time::sleep(Duration::from_secs(9)).await;
            Ok(b"crl".to_vec())
        };

        assert_eq!(within_deadline(answer).await, Ok(b"crl".to_vec()));
    }

    #[tokio::test]
    async fn spec_2130_4_a_private_address_is_not_contacted_unless_allowed() {
        let transport = ReqwestRevocationTransport::new(PrivateEndpoints::Forbidden);

        for url in [
            "http://127.0.0.1:9/ca.crl",
            "http://10.0.0.1/ca.crl",
            "http://192.168.1.1/ocsp",
            "http://[::1]:9/ca.crl",
            "http://169.254.169.254/ca.crl",
        ] {
            assert_eq!(transport.get(url, 16).await, Err(FORBIDDEN), "{url}");
            assert_eq!(
                transport.post(url, Vec::new(), 16).await,
                Err(FORBIDDEN),
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn a_link_local_address_is_never_contacted() {
        let transport = ReqwestRevocationTransport::new(PrivateEndpoints::Allowed);

        assert_eq!(
            transport.get("http://169.254.169.254/ca.crl", 16).await,
            Err(FORBIDDEN)
        );
    }

    #[tokio::test]
    async fn what_is_not_an_http_url_is_not_fetched() {
        let transport = ReqwestRevocationTransport::new(PrivateEndpoints::Allowed);

        for url in [
            "not a url",
            "ftp://pki.example/ca.crl",
            "file:///etc/ca.crl",
        ] {
            assert!(transport.get(url, 16).await.is_err(), "{url}");
        }
    }
}
