use criterion::{Criterion, black_box, criterion_group, criterion_main};
use ferriskey_core::domain::authentication::client_assertion::ports::{
    ClientAssertionVerifier, ClientCertificateVerifier,
};
use ferriskey_core::domain::authentication::client_authentication::{
    ClientAssertion, ClientCredential, ClientGrant, ClientPresentation, ClientProof,
    authenticate_client,
};
use ferriskey_core::domain::authentication::entities::AuthProtocol;
use ferriskey_core::domain::certificate::ClientCertificate;
use ferriskey_core::domain::client::entities::{Client, ClientConfig, ClientType};
use ferriskey_core::domain::common::entities::app_errors::CoreError;
use ferriskey_domain::realm::RealmId;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use uuid::Uuid;

const SECRET: &str = "4c1f2d8e9b7a6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b";

fn confidential_client() -> Client {
    Client::new(ClientConfig {
        realm_id: RealmId::from(Uuid::new_v4()),
        name: "orders-api".to_string(),
        client_id: "orders-api".to_string(),
        secret: Some(SECRET.to_string()),
        enabled: true,
        protocol: AuthProtocol::OpenIdConnect,
        public_client: false,
        service_account_enabled: true,
        client_type: ClientType::Confidential,
        direct_access_grants_enabled: None,
        oauth_device_code_grant_enabled: None,
        token_exchange_enabled: None,
        access_token_lifetime: None,
        refresh_token_lifetime: None,
        id_token_lifetime: None,
        temporary_token_lifetime: None,
    })
}

struct SecretsOnly;

impl ClientAssertionVerifier for SecretsOnly {
    async fn verify(
        &self,
        _client: &Client,
        _assertion: &ClientAssertion,
    ) -> Result<ClientProof, CoreError> {
        Err(CoreError::ClientAuthenticationFailed)
    }
}

impl ClientCertificateVerifier for SecretsOnly {
    async fn verify_certificate(
        &self,
        _client: &Client,
        _certificate: &ClientCertificate,
    ) -> Result<ClientProof, CoreError> {
        Err(CoreError::ClientAuthenticationFailed)
    }
}

fn only(credential: &ClientCredential) -> ClientPresentation<'_> {
    ClientPresentation {
        credential,
        certificate: None,
    }
}

fn ready<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => unreachable!("the secret path never waits"),
    }
}

fn client_credentials(c: &mut Criterion) {
    let client = confidential_client();
    let secret = ClientCredential::secret(SECRET);
    let wrong = ClientCredential::secret("not-the-secret");

    c.bench_function(
        "client_credentials: authenticate a confidential client",
        |b| {
            b.iter(|| {
                ready(authenticate_client(
                    &SecretsOnly,
                    black_box(&client),
                    only(black_box(&secret)),
                    ClientGrant::ClientCredentials,
                ))
                .expect("the secret matches")
            })
        },
    );

    c.bench_function("client_credentials: refuse a wrong client secret", |b| {
        b.iter(|| {
            ready(authenticate_client(
                &SecretsOnly,
                black_box(&client),
                only(black_box(&wrong)),
                ClientGrant::ClientCredentials,
            ))
            .is_err()
        })
    });
}

criterion_group!(benches, client_credentials);
criterion_main!(benches);
