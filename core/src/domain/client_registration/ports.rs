use std::net::IpAddr;

use crate::domain::client_registration::entities::{
    CertificateHandling, ClientRegistrationRequest, ClientRegistrationResponse, RegistrationError,
};

pub trait ClientRegistrationService: Send + Sync {
    fn register(
        &self,
        realm_name: &str,
        source_ip: Option<IpAddr>,
        request: ClientRegistrationRequest,
        certificates: CertificateHandling,
    ) -> impl Future<Output = Result<ClientRegistrationResponse, RegistrationError>> + Send;
}
