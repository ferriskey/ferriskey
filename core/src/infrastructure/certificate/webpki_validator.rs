use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future;
use rustls_pki_types::{CertificateDer, UnixTime};
use tokio::task::spawn_blocking;
use tracing::warn;
use webpki::{
    ALL_VERIFICATION_ALGS, CertRevocationList, EndEntityCert, Error, ExpirationPolicy, KeyUsage,
    RevocationCheckDepth, RevocationOptionsBuilder, UnknownStatusPolicy, anchor_from_trusted_cert,
};

use super::revocation::crl::CrlCache;
use super::revocation::ocsp::OcspCache;
use super::revocation::transport::RevocationTransport;
use super::revocation::{Clock, RevocationStatus, without_query};
use crate::domain::certificate::{
    CertificateTrustError, CertificateTrustValidator, ClientCertificate, TrustAnchor,
    UnknownRevocationStatus,
};

const ANCHORS_CHECKED_TOGETHER: usize = 4;

#[derive(Debug)]
pub struct WebpkiTrustValidator<H: RevocationTransport> {
    transport: H,
    crls: CrlCache,
    ocsp: OcspCache,
}

impl<H: RevocationTransport> WebpkiTrustValidator<H> {
    pub fn new(transport: H) -> Self {
        Self {
            transport,
            crls: CrlCache::default(),
            ocsp: OcspCache::default(),
        }
    }

    async fn revocation_status(
        &self,
        certificate: &ClientCertificate,
        issuer: &TrustAnchor,
        clock: Clock,
    ) -> RevocationStatus {
        if let Some(url) = &issuer.revocation.ocsp_url {
            let status = self
                .ocsp
                .status(
                    &self.transport,
                    url,
                    &issuer.certificate_der,
                    certificate.der(),
                    clock,
                )
                .await;
            if status != RevocationStatus::Unknown {
                return status;
            }
        }

        let Some(url) = &issuer.revocation.crl_url else {
            return RevocationStatus::Unknown;
        };
        let verified = {
            let (certificate, issuer) = (certificate.clone(), issuer.clone());
            move |crl: &CertRevocationList<'static>| {
                verified_status(&certificate, &issuer, clock.now(), crl)
            }
        };
        let answers = {
            let verified = verified.clone();
            move |crl: &CertRevocationList<'static>| verified(crl) != RevocationStatus::Unknown
        };

        let Some(crl) = self
            .crls
            .current(&self.transport, issuer, url, clock, answers)
            .await
        else {
            return RevocationStatus::Unknown;
        };
        match listed_status(certificate, &crl) {
            Some(status) => status,
            None => spawn_blocking(move || verified(&crl))
                .await
                .unwrap_or(RevocationStatus::Unknown),
        }
    }

    async fn not_revoked(
        &self,
        certificate: &ClientCertificate,
        issuer: &TrustAnchor,
        clock: Clock,
    ) -> Result<(), CertificateTrustError> {
        let status = self.revocation_status(certificate, issuer, clock).await;

        match (status, issuer.revocation.unknown_status) {
            (RevocationStatus::Good, _) => Ok(()),
            (RevocationStatus::Unknown, UnknownRevocationStatus::Accept) => {
                warn!(
                    trust_anchor.id = %issuer.id,
                    trust_anchor.name = %issuer.name,
                    ocsp.url = issuer.revocation.ocsp_url.as_deref().map(without_query),
                    crl.url = issuer.revocation.crl_url.as_deref().map(without_query),
                    "accepted a certificate whose revocation status could not be read"
                );
                Ok(())
            }
            (RevocationStatus::Revoked, _) => Err(CertificateTrustError::Revoked),
            (RevocationStatus::Unknown, UnknownRevocationStatus::Refuse) => {
                Err(CertificateTrustError::RevocationStatusUnknown)
            }
        }
    }
}

fn unix_time(at: DateTime<Utc>) -> UnixTime {
    let seconds = u64::try_from(at.timestamp()).unwrap_or(0);
    UnixTime::since_unix_epoch(Duration::from_secs(seconds))
}

fn refusal(error: Error) -> CertificateTrustError {
    match error {
        Error::UnknownIssuer | Error::InvalidSignatureForPublicKey => {
            CertificateTrustError::UnknownIssuer
        }
        Error::CertExpired { .. } | Error::CertNotValidYet { .. } => {
            CertificateTrustError::NotValidAtThisTime
        }
        Error::RequiredEkuNotFoundContext(_) => CertificateTrustError::NotForClientAuthentication,
        Error::CertRevoked => CertificateTrustError::Revoked,
        other => CertificateTrustError::Invalid(other.to_string()),
    }
}

fn issued_by(
    certificate: &ClientCertificate,
    anchor: &TrustAnchor,
    at: DateTime<Utc>,
    crl: Option<&CertRevocationList<'_>>,
) -> Result<(), Error> {
    let presented = CertificateDer::from(certificate.der());
    let end_entity = EndEntityCert::try_from(&presented)?;
    let trusted = CertificateDer::from(anchor.certificate_der.as_slice());
    let anchors = [anchor_from_trusted_cert(&trusted)?];

    let crls: Vec<&CertRevocationList<'_>> = crl.into_iter().collect();
    let revocation = match crls.is_empty() {
        true => None,
        false => Some(
            RevocationOptionsBuilder::new(&crls)
                .map_err(|_| Error::UnknownRevocationStatus)?
                .with_depth(RevocationCheckDepth::EndEntity)
                .with_status_policy(UnknownStatusPolicy::Deny)
                .with_expiration_policy(ExpirationPolicy::Enforce)
                .build(),
        ),
    };

    end_entity
        .verify_for_usage(
            ALL_VERIFICATION_ALGS,
            &anchors,
            &[],
            unix_time(at),
            KeyUsage::client_auth(),
            revocation,
            None,
        )
        .map(|_| ())
}

/// Checks the signature of the list, which reads all of it.
fn verified_status(
    certificate: &ClientCertificate,
    issuer: &TrustAnchor,
    at: DateTime<Utc>,
    crl: &CertRevocationList<'static>,
) -> RevocationStatus {
    match issued_by(certificate, issuer, at, Some(crl)) {
        Ok(()) => RevocationStatus::Good,
        Err(Error::CertRevoked) => RevocationStatus::Revoked,
        Err(_) => RevocationStatus::Unknown,
    }
}

/// Looks a certificate up in a list the cache serves. The cache only keeps lists
/// whose signature its issuer made, so a list that covers every certificate of
/// that issuer needs no other check. One with an issuing distribution point may
/// not cover this certificate: it gives `None`.
fn listed_status(
    certificate: &ClientCertificate,
    crl: &CertRevocationList<'static>,
) -> Option<RevocationStatus> {
    if crl.issuing_distribution_point().is_some() {
        return None;
    }
    let presented = CertificateDer::from(certificate.der());
    let serial = EndEntityCert::try_from(&presented).ok()?;

    Some(match crl.find_serial(serial.serial()) {
        Ok(None) => RevocationStatus::Good,
        Ok(Some(_)) => RevocationStatus::Revoked,
        Err(_) => RevocationStatus::Unknown,
    })
}

fn in_force(anchor: &TrustAnchor, at: DateTime<Utc>) -> bool {
    anchor.not_before <= at && at < anchor.not_after
}

/// Reading a revocation status can outlast the certificate.
fn still_valid(
    certificate: &ClientCertificate,
    issuer: &TrustAnchor,
    at: DateTime<Utc>,
) -> Result<(), CertificateTrustError> {
    issued_by(certificate, issuer, at, None).map_err(refusal)
}

/// The anchors that have to accept the certificate once one in force issued it.
/// An authority renewed with its key also issued the certificates of the anchor
/// it replaces: when none in force checks revocation, the replaced ones still do.
fn revocation_checks<'a>(
    certificate: &ClientCertificate,
    anchors: &'a [TrustAnchor],
    at: DateTime<Utc>,
) -> Result<Vec<&'a TrustAnchor>, CertificateTrustError> {
    let mut reason = CertificateTrustError::UnknownIssuer;
    let mut issuers = Vec::new();
    let mut expired = Vec::new();

    for anchor in anchors {
        match issued_by(certificate, anchor, at, None).map_err(refusal) {
            Ok(()) if in_force(anchor, at) => issuers.push(anchor),
            Ok(()) => {
                reason = CertificateTrustError::NotValidAtThisTime;
                if anchor.not_after <= at {
                    expired.push(anchor);
                }
            }
            Err(CertificateTrustError::UnknownIssuer) => {}
            Err(other) => reason = other,
        }
    }

    if issuers.is_empty() {
        return Err(reason);
    }
    for checking in [issuers, expired] {
        let checking: Vec<&TrustAnchor> = checking
            .into_iter()
            .filter(|anchor| anchor.revocation.is_checked())
            .collect();
        if !checking.is_empty() {
            return Ok(checking);
        }
    }
    Ok(Vec::new())
}

impl<H: RevocationTransport> CertificateTrustValidator for WebpkiTrustValidator<H> {
    async fn validate(
        &self,
        certificate: &ClientCertificate,
        anchors: &[TrustAnchor],
        at: DateTime<Utc>,
    ) -> Result<(), CertificateTrustError> {
        let clock = Clock::starting_at(at);
        let checked = revocation_checks(certificate, anchors, at)?;

        for together in checked.chunks(ANCHORS_CHECKED_TOGETHER) {
            let mut verdicts = Vec::with_capacity(together.len());
            for issuer in together {
                verdicts.push(self.not_revoked(certificate, issuer, clock));
            }
            future::join_all(verdicts)
                .await
                .into_iter()
                .collect::<Result<(), _>>()?;
        }

        match checked.first() {
            Some(issuer) => still_valid(certificate, issuer, clock.now()),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::{Duration as Span, TimeZone};
    use der::asn1::{BitString, GeneralizedTime, Null, ObjectIdentifier, OctetString};
    use der::{Decode, Encode};
    use futures::{FutureExt, poll};
    use rcgen::{
        BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
        CrlIssuingDistributionPoint, CrlScope, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyIdMethod, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, RevokedCertParams,
        SerialNumber, SigningKey,
    };
    use tokio::sync::Semaphore;
    use uuid::Uuid;
    use x509_cert::Certificate;
    use x509_cert::spki::AlgorithmIdentifierOwned;
    use x509_ocsp::{
        BasicOcspResponse, CertStatus, OcspGeneralizedTime, OcspRequest, OcspResponse,
        OcspResponseStatus, ResponderId, ResponseBytes, ResponseData, RevokedInfo, SingleResponse,
        Version,
    };

    use super::*;
    use crate::domain::certificate::{
        RevocationSettings, parse_ca_certificate_pem, parse_client_certificate,
    };
    use crate::domain::realm::entities::RealmId;
    use crate::infrastructure::certificate::revocation::crl::{
        MAX_CACHED_BYTES, MAX_CRL_BYTES, bytes_in_memory,
    };
    use crate::infrastructure::certificate::revocation::transport::TransportError;

    const CRL_URL: &str = "http://pki.example/ca.crl";
    const OCSP_URL: &str = "http://ocsp.example/";
    const ECDSA_WITH_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
    const BASIC_RESPONSE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1.1");
    const BILLING_SERIAL: u64 = 0x1001;
    const PAYROLL_SERIAL: u64 = 0x1002;
    const FIRST_OTHER_SERIAL: u64 = 0x4000_0000_0000_0000;
    const CRL_ENTRY_BYTES: usize = 27;
    const FIVE_MEBIBYTES: usize = 5 * 1024 * 1024;

    type Responder = Box<dyn Fn(&[u8]) -> Result<Vec<u8>, TransportError> + Send + Sync>;

    #[derive(Default)]
    struct Sources {
        crl: Mutex<Option<Vec<u8>>>,
        responder: Mutex<Option<Responder>>,
        gets: AtomicUsize,
        posts: AtomicUsize,
    }

    impl Sources {
        fn serving_crl(crl: Vec<u8>) -> Arc<Self> {
            let sources = Self::default();
            sources.publish(Some(crl));
            Arc::new(sources)
        }

        fn answering(responder: Responder) -> Arc<Self> {
            let sources = Self::default();
            *sources.responder.lock().expect("lock") = Some(responder);
            Arc::new(sources)
        }

        fn publish(&self, crl: Option<Vec<u8>>) {
            *self.crl.lock().expect("lock") = crl;
        }

        fn answer_with(&self, responder: Responder) {
            *self.responder.lock().expect("lock") = Some(responder);
        }

        fn gets(&self) -> usize {
            self.gets.load(Ordering::SeqCst)
        }

        fn posts(&self) -> usize {
            self.posts.load(Ordering::SeqCst)
        }
    }

    impl RevocationTransport for Arc<Sources> {
        async fn get(&self, _url: &str, limit: usize) -> Result<Vec<u8>, TransportError> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.crl
                .lock()
                .expect("lock")
                .clone()
                .filter(|crl| crl.len() <= limit)
                .ok_or(TransportError("unreachable"))
        }

        async fn post(
            &self,
            _url: &str,
            body: Vec<u8>,
            _limit: usize,
        ) -> Result<Vec<u8>, TransportError> {
            self.posts.fetch_add(1, Ordering::SeqCst);
            match self.responder.lock().expect("lock").as_ref() {
                Some(responder) => responder(&body),
                None => Err(TransportError("unreachable")),
            }
        }
    }

    const EVERY_FETCH: usize = 16;

    struct Held {
        sources: Arc<Sources>,
        let_through: Semaphore,
        started: AtomicUsize,
    }

    impl Held {
        fn holding(sources: &Arc<Sources>) -> Arc<Self> {
            Arc::new(Self {
                sources: Arc::clone(sources),
                let_through: Semaphore::new(0),
                started: AtomicUsize::new(0),
            })
        }

        fn let_through(&self, fetches: usize) {
            self.let_through.add_permits(fetches);
        }

        fn started(&self) -> usize {
            self.started.load(Ordering::SeqCst)
        }

        async fn its_turn(&self) {
            self.started.fetch_add(1, Ordering::SeqCst);
            self.let_through
                .acquire()
                .await
                .expect("open semaphore")
                .forget();
        }
    }

    impl RevocationTransport for Arc<Held> {
        async fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, TransportError> {
            self.its_turn().await;
            self.sources.get(url, limit).await
        }

        async fn post(
            &self,
            url: &str,
            body: Vec<u8>,
            limit: usize,
        ) -> Result<Vec<u8>, TransportError> {
            self.its_turn().await;
            self.sources.post(url, body, limit).await
        }
    }

    const TEN_SECONDS: Duration = Duration::from_secs(10);

    struct Slow {
        sources: Arc<Sources>,
        takes: Duration,
    }

    impl Slow {
        fn taking(sources: &Arc<Sources>, takes: Duration) -> Arc<Self> {
            Arc::new(Self {
                sources: Arc::clone(sources),
                takes,
            })
        }
    }

    impl RevocationTransport for Arc<Slow> {
        async fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, TransportError> {
            tokio::time::sleep(self.takes).await;
            self.sources.get(url, limit).await
        }

        async fn post(
            &self,
            url: &str,
            body: Vec<u8>,
            limit: usize,
        ) -> Result<Vec<u8>, TransportError> {
            tokio::time::sleep(self.takes).await;
            self.sources.post(url, body, limit).await
        }
    }

    pub(crate) struct Authority {
        pub(crate) anchor: TrustAnchor,
        issuer: Issuer<'static, KeyPair>,
        key: Vec<u8>,
    }

    fn named(common_name: &str) -> CertificateParams {
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(DnType::CountryName, "FR");
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params
    }

    fn authority_named(common_name: &str) -> CertificateParams {
        let mut params = named(common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        params
    }

    pub(crate) fn new_authority(common_name: &str) -> Authority {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key");
        let params = authority_named(common_name);
        let certificate = params.self_signed(&key).expect("self sign");
        let parsed = parse_ca_certificate_pem(&certificate.pem()).expect("parse authority");
        let now = Utc::now();

        Authority {
            anchor: TrustAnchor {
                id: Uuid::new_v4(),
                realm_id: RealmId::from(Uuid::new_v4()),
                name: common_name.to_string(),
                certificate_der: parsed.der,
                thumbprint: parsed.thumbprint,
                subject: parsed.subject,
                not_before: parsed.not_before,
                not_after: parsed.not_after,
                created_at: now,
                updated_at: now,
                revocation: RevocationSettings::default(),
            },
            key: key.serialize_der(),
            issuer: Issuer::new(params, key),
        }
    }

    fn published_on(year: i32, month: u8, day: u8) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, u32::from(month), u32::from(day), 0, 0, 0)
            .single()
            .expect("date")
    }

    impl Authority {
        pub(crate) fn issue(&self, params: &CertificateParams) -> ClientCertificate {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key");
            let certificate = params.signed_by(&key, &self.issuer).expect("issue");

            parse_client_certificate(certificate.der()).expect("parse leaf")
        }

        pub(crate) fn client(&self, common_name: &str) -> ClientCertificate {
            let mut params = named(common_name);
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
            self.issue(&params)
        }

        fn numbered(&self, common_name: &str, serial: u64) -> ClientCertificate {
            let mut params = named(common_name);
            params.serial_number = Some(SerialNumber::from(serial));
            self.issue(&params)
        }

        fn checking(mut self, crl_url: Option<&str>, ocsp_url: Option<&str>) -> Self {
            self.anchor.revocation.crl_url = crl_url.map(str::to_string);
            self.anchor.revocation.ocsp_url = ocsp_url.map(str::to_string);
            self
        }

        fn accepting_unknown_status(mut self) -> Self {
            self.anchor.revocation.unknown_status = UnknownRevocationStatus::Accept;
            self
        }

        fn crl_of_december(&self, revoked: &[u64]) -> Vec<u8> {
            self.crl_published_on_december(1, revoked)
        }

        fn crl_published_on_december(&self, day: u8, revoked: &[u64]) -> Vec<u8> {
            self.crl_of_december_days(day, 31, revoked)
        }

        fn crl_of_december_days(&self, published: u8, expires: u8, revoked: &[u64]) -> Vec<u8> {
            self.signed_crl(published, expires, None, revoked)
        }

        fn crl_covering_only(&self, scope: CrlScope, revoked: &[u64]) -> Vec<u8> {
            self.signed_crl(1, 31, Some(scope), revoked)
        }

        fn signed_crl(
            &self,
            published: u8,
            expires: u8,
            scope: Option<CrlScope>,
            revoked: &[u64],
        ) -> Vec<u8> {
            CertificateRevocationListParams {
                this_update: rcgen::date_time_ymd(2026, 12, published),
                next_update: rcgen::date_time_ymd(2026, 12, expires),
                crl_number: SerialNumber::from(u64::from(published)),
                issuing_distribution_point: scope.map(|scope| CrlIssuingDistributionPoint {
                    distribution_point: CrlDistributionPoint {
                        uris: vec![CRL_URL.to_string()],
                    },
                    scope: Some(scope),
                }),
                revoked_certs: revoked
                    .iter()
                    .map(|serial| RevokedCertParams {
                        serial_number: SerialNumber::from(*serial),
                        revocation_time: rcgen::date_time_ymd(2026, 12, 1),
                        reason_code: None,
                        invalidity_date: None,
                    })
                    .collect(),
                key_identifier_method: KeyIdMethod::Sha256,
            }
            .signed_by(&self.issuer)
            .expect("sign crl")
            .der()
            .to_vec()
        }

        fn crl_revoking_others(&self, others: usize) -> Vec<u8> {
            let others: Vec<u64> = (FIRST_OTHER_SERIAL..).take(others).collect();
            self.crl_of_december(&others)
        }

        fn signing_key(&self) -> KeyPair {
            KeyPair::try_from(self.key.as_slice()).expect("signing key")
        }

        fn renewed(&self) -> TrustAnchor {
            let mut params = authority_named(&self.anchor.name);
            params.serial_number = Some(SerialNumber::from(2_u64));
            let certificate = params.self_signed(&self.signing_key()).expect("self sign");
            let parsed = parse_ca_certificate_pem(&certificate.pem()).expect("parse authority");

            TrustAnchor {
                id: Uuid::new_v4(),
                certificate_der: parsed.der,
                thumbprint: parsed.thumbprint,
                not_before: parsed.not_before,
                not_after: parsed.not_after,
                ..self.anchor.clone()
            }
        }

        fn delegate(&self, usage: ExtendedKeyUsagePurpose) -> (KeyPair, Vec<u8>) {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key");
            let mut params = named("OCSP responder");
            params.extended_key_usages = vec![usage];
            let certificate = params
                .signed_by(&key, &self.issuer)
                .expect("issue delegate");

            (key, certificate.der().to_vec())
        }
    }

    fn mid_december() -> DateTime<Utc> {
        published_on(2026, 12, 10)
    }

    fn generalized(at: DateTime<Utc>) -> OcspGeneralizedTime {
        let seconds = u64::try_from(at.timestamp()).expect("after the epoch");
        OcspGeneralizedTime(
            GeneralizedTime::from_unix_duration(Duration::from_secs(seconds)).expect("time"),
        )
    }

    enum Nonce {
        Left,
        Echoed,
        OfAnotherRequest,
    }

    struct Answer {
        nonce: Nonce,
        status: CertStatus,
        this_update: DateTime<Utc>,
        next_update: Option<DateTime<Utc>>,
        response_status: OcspResponseStatus,
        delegate: Option<Vec<u8>>,
        about_another_certificate: bool,
    }

    impl Answer {
        fn of(status: CertStatus) -> Self {
            Self {
                nonce: Nonce::Left,
                status,
                this_update: mid_december() - Span::hours(1),
                next_update: Some(mid_december() + Span::hours(6)),
                response_status: OcspResponseStatus::Successful,
                delegate: None,
                about_another_certificate: false,
            }
        }

        fn good() -> Self {
            Self::of(CertStatus::Good(Null))
        }

        fn revoked() -> Self {
            Self::of(CertStatus::Revoked(RevokedInfo {
                revocation_time: generalized(mid_december() - Span::days(1)),
                revocation_reason: None,
            }))
        }

        fn signed_by(self, signer: &KeyPair, request: &[u8]) -> Vec<u8> {
            let request = OcspRequest::from_der(request).expect("ocsp request");
            let mut cert_id = request.tbs_request.request_list[0].req_cert.clone();
            if self.about_another_certificate {
                cert_id.issuer_key_hash = OctetString::new(vec![0; 20]).expect("hash");
            }

            let mut nonce = request.tbs_request.request_extensions.expect("a nonce");
            let response_extensions = match self.nonce {
                Nonce::Left => None,
                Nonce::Echoed => Some(nonce),
                Nonce::OfAnotherRequest => {
                    nonce[0].extn_value = OctetString::new(vec![4, 1, 0]).expect("nonce");
                    Some(nonce)
                }
            };

            let data = ResponseData {
                version: Version::V1,
                responder_id: ResponderId::ByKey(OctetString::new(vec![7; 20]).expect("key hash")),
                produced_at: generalized(self.this_update),
                responses: vec![SingleResponse {
                    cert_id,
                    cert_status: self.status,
                    this_update: generalized(self.this_update),
                    next_update: self.next_update.map(generalized),
                    single_extensions: None,
                }],
                response_extensions,
            };
            let signature = signer
                .sign(&data.to_der().expect("encode response data"))
                .expect("sign response");
            let basic = BasicOcspResponse {
                tbs_response_data: data,
                signature_algorithm: AlgorithmIdentifierOwned {
                    oid: ECDSA_WITH_SHA256,
                    parameters: None,
                },
                signature: BitString::from_bytes(&signature).expect("signature"),
                certs: self.delegate.map(|delegate| {
                    vec![Certificate::from_der(&delegate).expect("delegate certificate")]
                }),
            };

            OcspResponse {
                response_status: self.response_status,
                response_bytes: Some(ResponseBytes {
                    response_type: BASIC_RESPONSE,
                    response: OctetString::new(basic.to_der().expect("encode basic response"))
                        .expect("octets"),
                }),
            }
            .to_der()
            .expect("encode response")
        }
    }

    fn responder(signer: KeyPair, answer: fn() -> Answer) -> Responder {
        Box::new(move |request| Ok(answer().signed_by(&signer, request)))
    }

    fn validator(sources: &Arc<Sources>) -> WebpkiTrustValidator<Arc<Sources>> {
        WebpkiTrustValidator::new(Arc::clone(sources))
    }

    async fn validate(
        certificate: &ClientCertificate,
        anchors: &[TrustAnchor],
    ) -> Result<(), CertificateTrustError> {
        validator(&Arc::new(Sources::default()))
            .validate(certificate, anchors, Utc::now())
            .await
    }

    #[tokio::test]
    async fn spec_2129_1_a_certificate_issued_by_an_anchor_is_trusted() {
        let authority = new_authority("Example CA");
        let other = new_authority("Other CA");
        let certificate = authority.client("billing");

        assert_eq!(
            validate(&certificate, std::slice::from_ref(&authority.anchor)).await,
            Ok(())
        );
        assert_eq!(
            validate(&certificate, &[other.anchor, authority.anchor.clone()]).await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn a_certificate_without_extended_key_usage_is_trusted() {
        let authority = new_authority("Example CA");
        let certificate = authority.issue(&named("billing"));

        assert_eq!(validate(&certificate, &[authority.anchor]).await, Ok(()));
    }

    #[tokio::test]
    async fn spec_2129_3_a_certificate_of_an_unknown_issuer_is_refused() {
        let authority = new_authority("Example CA");
        let impostor = new_authority("Example CA");
        let certificate = impostor.client("billing");

        assert_eq!(
            validate(&certificate, &[authority.anchor]).await,
            Err(CertificateTrustError::UnknownIssuer)
        );
        assert_eq!(
            validate(&certificate, &[]).await,
            Err(CertificateTrustError::UnknownIssuer)
        );
    }

    #[tokio::test]
    async fn spec_2129_3_a_certificate_outside_its_validity_is_refused() {
        let authority = new_authority("Example CA");
        let other = new_authority("Other CA");
        let certificate = authority.client("billing");
        let anchors = [other.anchor, authority.anchor];
        let sources = Arc::new(Sources::default());

        for at in [
            Utc::now() + Span::days(365 * 5000),
            Utc::now() - Span::days(365 * 60),
        ] {
            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, at)
                    .await,
                Err(CertificateTrustError::NotValidAtThisTime),
                "{at}"
            );
        }
    }

    #[tokio::test]
    async fn a_server_only_certificate_is_refused() {
        let authority = new_authority("Example CA");
        let mut params = named("billing");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let certificate = authority.issue(&params);

        assert_eq!(
            validate(&certificate, &[authority.anchor]).await,
            Err(CertificateTrustError::NotForClientAuthentication)
        );
    }

    #[tokio::test]
    async fn a_certificate_authority_is_not_a_client_certificate() {
        let authority = new_authority("Example CA");
        let itself =
            parse_client_certificate(&authority.anchor.certificate_der).expect("parse authority");

        assert!(validate(&itself, &[authority.anchor]).await.is_err());
    }

    #[tokio::test]
    async fn an_anchor_without_a_revocation_source_asks_nothing() {
        let authority = new_authority("Example CA");
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Arc::new(Sources::default());

        assert_eq!(
            validator(&sources)
                .validate(&certificate, &[authority.anchor], mid_december())
                .await,
            Ok(())
        );
        assert_eq!((sources.gets(), sources.posts()), (0, 0));
    }

    #[tokio::test]
    async fn spec_2130_1_a_certificate_listed_in_the_crl_of_its_anchor_is_refused() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let revoked = authority.numbered("billing", BILLING_SERIAL);
        let valid = authority.numbered("payroll", PAYROLL_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[BILLING_SERIAL]));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        assert_eq!(
            validator.validate(&revoked, &anchors, mid_december()).await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!(
            validator.validate(&valid, &anchors, mid_december()).await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn spec_2130_3_an_unreadable_status_refuses_unless_the_anchor_accepts_it() {
        let strict = new_authority("Strict CA").checking(Some(CRL_URL), Some(OCSP_URL));
        let lenient = new_authority("Lenient CA")
            .checking(Some(CRL_URL), Some(OCSP_URL))
            .accepting_unknown_status();
        let sources = Arc::new(Sources::default());
        let validator = validator(&sources);

        assert_eq!(
            validator
                .validate(
                    &strict.numbered("billing", BILLING_SERIAL),
                    &[strict.anchor],
                    mid_december()
                )
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
        assert_eq!(
            validator
                .validate(
                    &lenient.numbered("billing", BILLING_SERIAL),
                    &[lenient.anchor],
                    mid_december()
                )
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn a_crl_is_fetched_again_only_after_an_hour() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for minutes in [0, 10, 59] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        mid_december() + Span::minutes(minutes)
                    )
                    .await,
                Ok(())
            );
        }
        assert_eq!(sources.gets(), 1);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(61))
                .await,
            Ok(())
        );
        assert_eq!(sources.gets(), 2);
    }

    #[tokio::test]
    async fn a_newly_published_revocation_is_seen_at_the_next_fetch() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let validator = validator(&sources);
        let revoked = authority.crl_of_december(&[BILLING_SERIAL]);
        let anchors = [authority.anchor];

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.publish(Some(revoked));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(61))
                .await,
            Err(CertificateTrustError::Revoked)
        );
    }

    #[tokio::test]
    async fn an_older_crl_never_replaces_the_one_in_use() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources =
            Sources::serving_crl(authority.crl_published_on_december(5, &[BILLING_SERIAL]));
        let validator = validator(&sources);
        let before_the_revocation = authority.crl_published_on_december(1, &[]);
        let anchors = [authority.anchor];

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        sources.publish(Some(before_the_revocation));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(61))
                .await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!(sources.gets(), 2);
    }

    #[tokio::test]
    async fn an_older_crl_is_asked_for_again_after_half_a_minute() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_published_on_december(5, &[]));
        let validator = validator(&sources);
        let rolled_back = authority.crl_published_on_december(1, &[]);
        let revoking = authority.crl_published_on_december(9, &[BILLING_SERIAL]);
        let anchors = [authority.anchor];
        let an_hour_later = mid_december() + Span::minutes(61);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.publish(Some(rolled_back));
        for seconds in [0, 29] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        an_hour_later + Span::seconds(seconds)
                    )
                    .await,
                Ok(())
            );
        }
        assert_eq!(sources.gets(), 2);
        sources.publish(Some(revoking));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, an_hour_later + Span::seconds(31))
                .await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!(sources.gets(), 3);
    }

    #[tokio::test]
    async fn a_full_crl_cache_drops_the_list_due_for_refresh_first() {
        let authority = new_authority("Example CA");
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let cache = CrlCache::holding(2, usize::MAX);
        let urls = [
            "http://pki.example/a.crl",
            "http://pki.example/b.crl",
            "http://pki.example/c.crl",
        ];

        for (minutes, url) in (0..).zip(urls) {
            let at = mid_december() + Span::minutes(minutes);
            assert!(
                cache
                    .current(
                        &sources,
                        &authority.anchor,
                        url,
                        Clock::starting_at(at),
                        |_| true
                    )
                    .await
                    .is_some()
            );
        }
        assert_eq!(sources.gets(), 3);

        let later = mid_december() + Span::minutes(10);
        assert!(
            cache
                .current(
                    &sources,
                    &authority.anchor,
                    urls[1],
                    Clock::starting_at(later),
                    |_| true
                )
                .await
                .is_some()
        );
        assert!(
            cache
                .current(
                    &sources,
                    &authority.anchor,
                    urls[2],
                    Clock::starting_at(later),
                    |_| true
                )
                .await
                .is_some()
        );
        assert_eq!(sources.gets(), 3);
        assert!(
            cache
                .current(
                    &sources,
                    &authority.anchor,
                    urls[0],
                    Clock::starting_at(later),
                    |_| true
                )
                .await
                .is_some()
        );
        assert_eq!(sources.gets(), 4);
    }

    fn in_another_realm(anchor: &TrustAnchor) -> TrustAnchor {
        TrustAnchor {
            realm_id: RealmId::from(Uuid::new_v4()),
            ..anchor.clone()
        }
    }

    async fn load(
        cache: &CrlCache,
        sources: &Arc<Sources>,
        issuer: &TrustAnchor,
        url: &str,
        minutes: i64,
    ) {
        let clock = Clock::starting_at(mid_december() + Span::minutes(minutes));
        assert!(
            cache
                .current(sources, issuer, url, clock, |_| true)
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn issue_2195_a_heavy_realm_gives_up_its_own_lists_first() {
        let light = new_authority("Light CA");
        let heavy = new_authority("Heavy CA");
        let small = light.crl_of_december(&[]);
        let large = heavy.crl_revoking_others(200);
        let small_bytes = bytes_in_memory(small.len(), 0);
        let large_bytes = bytes_in_memory(large.len(), 200);
        let cache = CrlCache::holding(256, small_bytes + 2 * large_bytes);
        let sources = Sources::serving_crl(small);

        load(&cache, &sources, &light.anchor, CRL_URL, 0).await;
        sources.publish(Some(large));
        for (minutes, url) in [(1, "a"), (2, "b"), (3, "c")] {
            let url = format!("http://heavy.example/{url}.crl");
            load(&cache, &sources, &heavy.anchor, &url, minutes).await;
        }
        assert_eq!(sources.gets(), 4);

        load(&cache, &sources, &light.anchor, CRL_URL, 4).await;
        for url in ["b", "c"] {
            let url = format!("http://heavy.example/{url}.crl");
            load(&cache, &sources, &heavy.anchor, &url, 4).await;
        }
        assert_eq!(sources.gets(), 4, "a list that had room was given up");

        load(
            &cache,
            &sources,
            &heavy.anchor,
            "http://heavy.example/a.crl",
            4,
        )
        .await;
        assert_eq!(sources.gets(), 5, "the byte budget was exceeded");
    }

    #[tokio::test]
    async fn issue_2195_a_list_heavier_than_every_realm_is_served_but_not_kept() {
        let first = new_authority("First CA");
        let second = new_authority("Second CA");
        let heavy = new_authority("Heavy CA");
        let small = first.crl_of_december(&[]);
        let large = heavy.crl_revoking_others(200);
        let cache = CrlCache::holding(
            256,
            bytes_in_memory(small.len(), 0) + bytes_in_memory(large.len(), 200),
        );
        let sources = Sources::serving_crl(small);

        load(&cache, &sources, &first.anchor, CRL_URL, 0).await;
        load(&cache, &sources, &second.anchor, CRL_URL, 1).await;
        sources.publish(Some(large));
        load(&cache, &sources, &heavy.anchor, CRL_URL, 2).await;
        assert_eq!(sources.gets(), 3);

        load(&cache, &sources, &first.anchor, CRL_URL, 3).await;
        load(&cache, &sources, &second.anchor, CRL_URL, 3).await;
        assert_eq!(sources.gets(), 3, "a lighter realm lost its list");

        load(&cache, &sources, &heavy.anchor, CRL_URL, 3).await;
        assert_eq!(sources.gets(), 4);
    }

    #[tokio::test]
    async fn issue_2195_a_realm_keeps_the_list_of_an_authority_another_realm_also_trusts() {
        let shared = new_authority("Shared CA");
        let light = shared.anchor.clone();
        let heavy = in_another_realm(&shared.anchor);
        let sources = Sources::serving_crl(shared.crl_of_december(&[]));
        let cache = CrlCache::holding(3, usize::MAX);

        load(&cache, &sources, &heavy, CRL_URL, 0).await;
        load(&cache, &sources, &light, CRL_URL, 1).await;
        for minutes in 2..=6 {
            let url = format!("http://heavy.example/{minutes}.crl");
            load(&cache, &sources, &heavy, &url, minutes).await;
        }
        let gets = sources.gets();

        load(&cache, &sources, &light, CRL_URL, 7).await;
        assert_eq!(sources.gets(), gets);
    }

    #[tokio::test]
    async fn issue_2195_a_list_several_realms_use_is_counted_once() {
        let shared = new_authority("Shared CA");
        let other = new_authority("Other CA");
        let largest = other.crl_revoking_others(300);
        let used_by_five = shared.crl_revoking_others(100);
        let cache = CrlCache::holding(
            256,
            bytes_in_memory(largest.len(), 300) + bytes_in_memory(used_by_five.len(), 100),
        );
        let sources = Sources::serving_crl(largest);

        load(&cache, &sources, &other.anchor, CRL_URL, 0).await;
        sources.publish(Some(used_by_five));
        let realms = [(); 5].map(|()| in_another_realm(&shared.anchor));
        for realm in realms.iter().chain(&realms) {
            load(&cache, &sources, realm, CRL_URL, 1).await;
        }
        assert_eq!(sources.gets(), 2);

        load(&cache, &sources, &other.anchor, CRL_URL, 2).await;
        assert_eq!(sources.gets(), 2, "a list was counted once per realm");
    }

    #[tokio::test]
    async fn issue_2195_a_list_that_left_after_a_failed_refresh_is_fetched_at_once() {
        let first = new_authority("First CA");
        let second = new_authority("Second CA");
        let sources = Sources::serving_crl(first.crl_of_december(&[]));
        let cache = CrlCache::holding(2, usize::MAX);

        load(&cache, &sources, &first.anchor, CRL_URL, 0).await;
        load(
            &cache,
            &sources,
            &first.anchor,
            "http://first.example/b.crl",
            1,
        )
        .await;
        sources.publish(None);
        load(&cache, &sources, &first.anchor, CRL_URL, 61).await;
        sources.publish(Some(second.crl_of_december(&[])));
        load(&cache, &sources, &second.anchor, CRL_URL, 61).await;
        assert_eq!(sources.gets(), 4);

        sources.publish(Some(first.crl_of_december(&[])));
        load(&cache, &sources, &first.anchor, CRL_URL, 61).await;
        assert_eq!(sources.gets(), 5);
    }

    #[tokio::test]
    async fn issue_2195_an_expired_list_gives_its_place_first() {
        let gone = new_authority("Gone CA");
        let crowded = new_authority("Crowded CA");
        let sources = Sources::serving_crl(gone.crl_of_december_days(1, 11, &[]));
        let cache = CrlCache::holding(3, usize::MAX);
        let expired = 24 * 60;

        load(&cache, &sources, &gone.anchor, CRL_URL, 0).await;
        sources.publish(Some(crowded.crl_of_december(&[])));
        let urls = ["a", "b", "c"].map(|name| format!("http://crowded.example/{name}.crl"));
        for (minutes, url) in (expired..).zip(&urls) {
            load(&cache, &sources, &crowded.anchor, url, minutes).await;
        }
        assert_eq!(sources.gets(), 4);

        for url in &urls {
            load(&cache, &sources, &crowded.anchor, url, expired + 3).await;
        }
        assert_eq!(sources.gets(), 4);
    }

    #[tokio::test]
    async fn issue_2195_a_realm_with_many_lists_gives_up_its_own_first() {
        let light = new_authority("Light CA");
        let crowded = new_authority("Crowded CA");
        let sources = Sources::serving_crl(light.crl_of_december(&[]));
        let cache = CrlCache::holding(3, usize::MAX);

        load(&cache, &sources, &light.anchor, CRL_URL, 0).await;
        for minutes in 1..=10 {
            let url = format!("http://crowded.example/{minutes}.crl");
            load(&cache, &sources, &crowded.anchor, &url, minutes).await;
        }
        assert_eq!(sources.gets(), 11);

        load(&cache, &sources, &light.anchor, CRL_URL, 11).await;
        assert_eq!(sources.gets(), 11);
    }

    #[tokio::test]
    async fn issue_2195_many_small_lists_do_not_push_out_a_single_large_one() {
        let large = new_authority("Large CA");
        let crowded = new_authority("Crowded CA");
        let sources = Sources::serving_crl(large.crl_revoking_others(200));
        let cache = CrlCache::holding(3, usize::MAX);

        load(&cache, &sources, &large.anchor, CRL_URL, 0).await;
        sources.publish(Some(crowded.crl_of_december(&[])));
        for minutes in 1..=5 {
            let url = format!("http://crowded.example/{minutes}.crl");
            load(&cache, &sources, &crowded.anchor, &url, minutes).await;
        }
        assert_eq!(sources.gets(), 6);

        load(&cache, &sources, &large.anchor, CRL_URL, 6).await;
        assert_eq!(sources.gets(), 6);
    }

    #[tokio::test]
    async fn issue_2195_requests_already_waiting_share_a_list_that_is_not_kept() {
        let authority = new_authority("Example CA");
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let held = Held::holding(&sources);
        let cache = CrlCache::holding(256, 0);
        let ask = || {
            let clock = Clock::starting_at(mid_december());
            cache.current(&held, &authority.anchor, CRL_URL, clock, |_| true)
        };

        let mut first = pin!(ask());
        let mut second = pin!(ask());
        let mut third = pin!(ask());
        let mut once_due = pin!(cache.current(
            &held,
            &authority.anchor,
            CRL_URL,
            Clock::starting_at(mid_december() + Span::minutes(61)),
            |_| true,
        ));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(second.as_mut()).is_pending());
        assert!(poll!(third.as_mut()).is_pending());
        assert!(poll!(once_due.as_mut()).is_pending());
        held.let_through(EVERY_FETCH);

        assert!(first.await.is_some());
        assert!(second.await.is_some());
        assert!(third.await.is_some());
        assert_eq!(sources.gets(), 1);

        assert!(once_due.await.is_some());
        assert_eq!(sources.gets(), 2, "a list due for refresh was handed over");

        assert!(ask().await.is_some());
        assert_eq!(sources.gets(), 3);
    }

    #[tokio::test]
    async fn issue_2195_a_realm_does_not_go_back_to_a_list_older_than_another_realm_read() {
        let authority = new_authority("Shared CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let older = authority.crl_published_on_december(1, &[]);
        let sources =
            Sources::serving_crl(authority.crl_published_on_december(9, &[BILLING_SERIAL]));
        let validator = WebpkiTrustValidator::new(Arc::clone(&sources));
        let elsewhere = [in_another_realm(&authority.anchor)];
        let here = [authority.anchor];

        assert_eq!(
            validator
                .validate(&certificate, &elsewhere, mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        sources.publish(Some(older));

        for minutes in [1, 61, 62] {
            let at = mid_december() + Span::minutes(minutes);
            assert_eq!(
                validator.validate(&certificate, &here, at).await,
                Err(CertificateTrustError::Revoked),
                "after {minutes} minutes"
            );
        }
    }

    #[tokio::test]
    async fn issue_2195_realms_asking_together_share_one_fetch() {
        let authority = new_authority("Shared CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let older = authority.crl_published_on_december(1, &[]);
        let sources =
            Sources::serving_crl(authority.crl_published_on_december(9, &[BILLING_SERIAL]));
        let held = Held::holding(&sources);
        let validator = WebpkiTrustValidator::new(Arc::clone(&held));
        let elsewhere = [in_another_realm(&authority.anchor)];
        let here = [authority.anchor];

        let mut first = pin!(validator.validate(&certificate, &elsewhere, mid_december()));
        let mut second = pin!(validator.validate(&certificate, &here, mid_december()));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(second.as_mut()).is_pending());

        held.let_through(1);
        assert_eq!(first.await, Err(CertificateTrustError::Revoked));
        sources.publish(Some(older));
        held.let_through(1);

        assert_eq!(second.await, Err(CertificateTrustError::Revoked));
        assert_eq!(sources.gets(), 1);
    }

    #[test]
    fn issue_2195_the_heaviest_list_read_fits_the_cache() {
        let smallest_entry = 22;
        let heaviest = bytes_in_memory(MAX_CRL_BYTES, MAX_CRL_BYTES / smallest_entry);

        assert!(heaviest < MAX_CACHED_BYTES, "{heaviest}");
    }

    #[tokio::test]
    async fn an_anchor_outside_its_own_validity_issues_nothing() {
        let authority = new_authority("Example CA");
        let certificate = authority.client("billing");
        let now = Utc::now();
        let expired = TrustAnchor {
            not_after: now - Span::days(1),
            ..authority.anchor.clone()
        };
        let not_yet_valid = TrustAnchor {
            not_before: now + Span::days(1),
            ..authority.anchor.clone()
        };

        for anchor in [expired, not_yet_valid] {
            assert_eq!(
                validate(&certificate, std::slice::from_ref(&anchor)).await,
                Err(CertificateTrustError::NotValidAtThisTime)
            );
        }
        assert_eq!(
            validate(&certificate, std::slice::from_ref(&authority.anchor)).await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn a_crl_that_cannot_be_refreshed_is_used_until_it_expires() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.publish(None);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, published_on(2026, 12, 20))
                .await,
            Ok(())
        );
        assert_eq!(
            validator
                .validate(&certificate, &anchors, published_on(2027, 1, 2))
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
    }

    #[tokio::test]
    async fn a_crl_that_another_authority_signed_or_that_is_not_a_crl_proves_nothing() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let impostor = new_authority("Example CA");
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor];

        for crl in [impostor.crl_of_december(&[]), b"not a crl".to_vec()] {
            let sources = Sources::serving_crl(crl);

            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, mid_december())
                    .await,
                Err(CertificateTrustError::RevocationStatusUnknown)
            );
        }
    }

    #[tokio::test]
    async fn a_crl_that_cannot_be_fetched_is_asked_for_again_only_after_half_a_minute() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let published = authority.crl_of_december(&[]);
        let anchors = [authority.anchor];

        for unusable in [None, Some(b"not a crl".to_vec())] {
            let sources = Arc::new(Sources::default());
            sources.publish(unusable);
            let validator = validator(&sources);

            for seconds in [0, 10, 29] {
                assert_eq!(
                    validator
                        .validate(
                            &certificate,
                            &anchors,
                            mid_december() + Span::seconds(seconds)
                        )
                        .await,
                    Err(CertificateTrustError::RevocationStatusUnknown)
                );
            }
            assert_eq!(sources.gets(), 1);
            sources.publish(Some(published.clone()));

            assert_eq!(
                validator
                    .validate(&certificate, &anchors, mid_december() + Span::seconds(31))
                    .await,
                Ok(())
            );
            assert_eq!(sources.gets(), 2);
        }
    }

    #[tokio::test]
    async fn a_refresh_that_fails_is_tried_again_only_after_half_a_minute() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let validator = validator(&sources);
        let anchors = [authority.anchor];
        let an_hour_later = mid_december() + Span::minutes(61);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.publish(None);

        for seconds in [0, 10, 29] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        an_hour_later + Span::seconds(seconds)
                    )
                    .await,
                Ok(())
            );
        }
        assert_eq!(sources.gets(), 2);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, an_hour_later + Span::seconds(31))
                .await,
            Ok(())
        );
        assert_eq!(sources.gets(), 3);
    }

    #[tokio::test]
    async fn requests_arriving_together_share_one_crl_fetch() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let held = Held::holding(&sources);
        let validator = WebpkiTrustValidator::new(Arc::clone(&held));
        let anchors = [authority.anchor];

        let mut first = pin!(validator.validate(&certificate, &anchors, mid_december()));
        let mut second = pin!(validator.validate(&certificate, &anchors, mid_december()));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(second.as_mut()).is_pending());
        held.let_through(EVERY_FETCH);

        assert_eq!(first.await, Ok(()));
        assert_eq!(second.await, Ok(()));
        assert_eq!(sources.gets(), 1);
    }

    #[tokio::test]
    async fn a_request_arriving_during_a_refresh_uses_the_crl_still_in_force() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let held = Held::holding(&sources);
        let validator = WebpkiTrustValidator::new(Arc::clone(&held));
        let anchors = [authority.anchor];
        let an_hour_later = mid_december() + Span::minutes(61);

        held.let_through(1);
        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );

        let mut refreshing = pin!(validator.validate(&certificate, &anchors, an_hour_later));
        assert!(poll!(refreshing.as_mut()).is_pending());
        assert_eq!(
            validator
                .validate(&certificate, &anchors, an_hour_later)
                .now_or_never(),
            Some(Ok(()))
        );
        held.let_through(EVERY_FETCH);

        assert_eq!(refreshing.await, Ok(()));
        assert_eq!(sources.gets(), 2);
    }

    #[tokio::test]
    async fn a_crl_kept_over_an_older_one_is_fetched_again_once_it_expires() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december_days(5, 11, &[]));
        let validator = validator(&sources);
        let anchors = [authority.anchor.clone()];
        let half_an_hour_before_it_expires =
            published_on(2026, 12, 10) + Span::minutes(23 * 60 + 30);
        let ten_minutes_after_it_expired = published_on(2026, 12, 11) + Span::minutes(10);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.publish(Some(authority.crl_of_december_days(1, 31, &[])));
        assert_eq!(
            validator
                .validate(&certificate, &anchors, half_an_hour_before_it_expires)
                .await,
            Ok(())
        );
        sources.publish(Some(authority.crl_of_december_days(10, 31, &[])));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, ten_minutes_after_it_expired)
                .await,
            Ok(())
        );
        assert_eq!(sources.gets(), 3);
    }

    #[tokio::test]
    async fn a_fetched_crl_that_proves_nothing_does_not_replace_the_one_in_use() {
        let impostor = new_authority("Example CA");
        let authority = new_authority("Example CA")
            .checking(Some(CRL_URL), None)
            .accepting_unknown_status();
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let in_use = authority.crl_published_on_december(5, &[BILLING_SERIAL]);
        let anchors = [authority.anchor.clone()];

        for proving_nothing in [
            impostor.crl_published_on_december(6, &[]),
            authority.crl_of_december_days(6, 7, &[]),
            b"not a crl".to_vec(),
        ] {
            let sources = Sources::serving_crl(in_use.clone());
            let validator = validator(&sources);
            assert_eq!(
                validator
                    .validate(&certificate, &anchors, mid_december())
                    .await,
                Err(CertificateTrustError::Revoked)
            );
            sources.publish(Some(proving_nothing));

            for minutes in [61, 62] {
                assert_eq!(
                    validator
                        .validate(
                            &certificate,
                            &anchors,
                            mid_december() + Span::minutes(minutes)
                        )
                        .await,
                    Err(CertificateTrustError::Revoked)
                );
            }
        }
    }

    #[tokio::test]
    async fn a_renewed_anchor_that_checks_revocation_is_not_bypassed_by_the_older_one() {
        let authority = new_authority("Example CA");
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[BILLING_SERIAL]));
        let mut renewed = authority.renewed();
        renewed.revocation.crl_url = Some(CRL_URL.to_string());
        let unchecked = authority.anchor.clone();

        for anchors in [
            [unchecked.clone(), renewed.clone()],
            [renewed.clone(), unchecked.clone()],
        ] {
            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, mid_december())
                    .await,
                Err(CertificateTrustError::Revoked)
            );
        }
        assert_eq!(
            validator(&sources)
                .validate(&certificate, &[unchecked], mid_december())
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn issue_2196_an_expired_anchor_checks_revocation_until_its_renewal_does() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let revoked = authority.numbered("billing", BILLING_SERIAL);
        let valid = authority.numbered("payroll", PAYROLL_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[BILLING_SERIAL]));
        let mut renewed = authority.renewed();
        renewed.revocation = RevocationSettings::default();
        let mut expired = authority.anchor.clone();
        expired.not_after = mid_december() - Span::days(1);
        let anchors = [expired.clone(), renewed.clone()];

        assert_eq!(
            validator(&sources)
                .validate(&revoked, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!(
            validator(&sources)
                .validate(&valid, &anchors, mid_december())
                .await,
            Ok(())
        );
        assert_eq!(
            validator(&sources)
                .validate(&valid, &[expired.clone()], mid_december())
                .await,
            Err(CertificateTrustError::NotValidAtThisTime)
        );

        renewed.revocation.ocsp_url = Some(OCSP_URL.to_string());
        let asked = Sources::answering(responder(authority.signing_key(), Answer::good));
        assert_eq!(
            validator(&asked)
                .validate(&valid, &[expired, renewed], mid_december())
                .await,
            Ok(())
        );
        assert_eq!((asked.gets(), asked.posts()), (0, 1));
    }

    #[tokio::test]
    async fn issue_2196_an_anchor_not_valid_yet_checks_nothing() {
        let authority = new_authority("Example CA");
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[BILLING_SERIAL]));
        let mut next = authority.renewed();
        next.revocation.crl_url = Some(CRL_URL.to_string());
        next.not_before = mid_december() + Span::days(1);
        let anchors = [authority.anchor.clone(), next];

        assert_eq!(
            validator(&sources)
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        assert_eq!(sources.gets(), 0);
    }

    #[tokio::test]
    async fn issue_2196_a_certificate_that_expires_during_the_check_is_refused() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), Some(OCSP_URL));
        let anchors = [authority.anchor.clone()];
        let last_second = published_on(2026, 12, 11) + Span::milliseconds(700);

        for (last_day, expected) in [
            (11, Err(CertificateTrustError::NotValidAtThisTime)),
            (12, Ok(())),
        ] {
            let mut params = named("billing");
            params.not_after = rcgen::date_time_ymd(2026, 12, last_day);
            let certificate = authority.issue(&params);
            let sources = Sources::serving_crl(authority.crl_of_december(&[]));
            let validator = validator(&sources);
            let loaded = validator
                .validate(&certificate, &anchors, last_second - Span::minutes(2))
                .await;
            assert_eq!(loaded, Ok(()));

            sources.answer_with(Box::new(|_| {
                std::thread::sleep(Duration::from_millis(600));
                Err(TransportError("timed out"))
            }));
            assert_eq!(
                validator
                    .validate(&certificate, &anchors, last_second)
                    .await,
                expected
            );
            assert_eq!(sources.gets(), 1);
        }
    }

    #[tokio::test]
    async fn issue_2196_a_list_that_expires_while_it_is_checked_is_not_used() {
        let authority = new_authority("Example CA");
        let slow = |_: &CertRevocationList<'static>| {
            std::thread::sleep(Duration::from_millis(600));
            true
        };

        for (left, usable) in [(300, false), (60_000, true)] {
            let sources = Sources::serving_crl(authority.crl_of_december_days(1, 11, &[]));
            let clock = Clock::starting_at(published_on(2026, 12, 11) - Span::milliseconds(left));
            let served = CrlCache::default()
                .current(&sources, &authority.anchor, CRL_URL, clock, slow)
                .await;

            assert_eq!(served.is_some(), usable, "{left} ms before it expires");
        }
    }

    #[tokio::test]
    async fn issue_2196_a_list_that_covers_other_certificates_proves_nothing() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let revoked = authority.numbered("billing", BILLING_SERIAL);
        let valid = authority.numbered("payroll", PAYROLL_SERIAL);
        let anchors = [authority.anchor.clone()];

        for (scope, about_revoked, about_valid) in [
            (
                CrlScope::UserCertsOnly,
                Err(CertificateTrustError::Revoked),
                Ok(()),
            ),
            (
                CrlScope::CaCertsOnly,
                Err(CertificateTrustError::RevocationStatusUnknown),
                Err(CertificateTrustError::RevocationStatusUnknown),
            ),
        ] {
            let sources =
                Sources::serving_crl(authority.crl_covering_only(scope, &[BILLING_SERIAL]));
            let validator = validator(&sources);

            for _ in 0..2 {
                assert_eq!(
                    validator.validate(&valid, &anchors, mid_december()).await,
                    about_valid
                );
                assert_eq!(
                    validator.validate(&revoked, &anchors, mid_december()).await,
                    about_revoked
                );
            }
        }
    }

    #[test]
    fn issue_2196_only_a_list_about_every_certificate_is_read_without_its_signature() {
        let authority = new_authority("Example CA");
        let revoked = authority.numbered("billing", BILLING_SERIAL);
        let valid = authority.numbered("payroll", PAYROLL_SERIAL);
        let read = |der: Vec<u8>| -> CertRevocationList<'static> {
            webpki::OwnedCertRevocationList::from_der(&der)
                .expect("crl")
                .into()
        };
        let complete = read(authority.crl_of_december(&[BILLING_SERIAL]));
        let partial = read(authority.crl_covering_only(CrlScope::UserCertsOnly, &[BILLING_SERIAL]));

        assert_eq!(
            listed_status(&revoked, &complete),
            Some(RevocationStatus::Revoked)
        );
        assert_eq!(
            listed_status(&valid, &complete),
            Some(RevocationStatus::Good)
        );
        assert_eq!(listed_status(&revoked, &partial), None);
    }

    #[tokio::test]
    async fn every_anchor_that_checks_revocation_has_to_accept_the_certificate() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[BILLING_SERIAL]));
        sources.answer_with(responder(authority.signing_key(), Answer::good));
        let mut renewed = authority.renewed();
        renewed.revocation.ocsp_url = None;
        renewed.revocation.crl_url = Some(CRL_URL.to_string());
        let vouched_by_its_responder = authority.anchor.clone();

        assert_eq!(
            validator(&sources)
                .validate(
                    &certificate,
                    std::slice::from_ref(&vouched_by_its_responder),
                    mid_december()
                )
                .await,
            Ok(())
        );
        assert_eq!(
            validator(&sources)
                .validate(
                    &certificate,
                    &[vouched_by_its_responder, renewed],
                    mid_december()
                )
                .await,
            Err(CertificateTrustError::Revoked)
        );
    }

    #[tokio::test]
    async fn two_authorities_publishing_at_one_address_each_get_their_own_list() {
        let retiring = new_authority("Example CA").checking(Some(CRL_URL), None);
        let replacing = new_authority("Example CA 2").checking(Some(CRL_URL), None);
        let sources = Sources::serving_crl(retiring.crl_of_december(&[]));
        let validator = validator(&sources);

        assert_eq!(
            validator
                .validate(
                    &retiring.numbered("billing", BILLING_SERIAL),
                    std::slice::from_ref(&retiring.anchor),
                    mid_december()
                )
                .await,
            Ok(())
        );
        sources.publish(Some(replacing.crl_of_december(&[PAYROLL_SERIAL])));

        assert_eq!(
            validator
                .validate(
                    &replacing.numbered("billing", BILLING_SERIAL),
                    std::slice::from_ref(&replacing.anchor),
                    mid_december() + Span::minutes(1)
                )
                .await,
            Ok(())
        );
        assert_eq!(
            validator
                .validate(
                    &replacing.numbered("payroll", PAYROLL_SERIAL),
                    std::slice::from_ref(&replacing.anchor),
                    mid_december() + Span::minutes(2)
                )
                .await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!(sources.gets(), 2);
    }

    #[tokio::test]
    async fn a_crl_dated_in_the_future_is_not_used() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let not_yet_in_force = authority.crl_of_december_days(20, 31, &[]);
        let anchors = [authority.anchor.clone()];

        let alone = Sources::serving_crl(not_yet_in_force.clone());
        assert_eq!(
            validator(&alone)
                .validate(&certificate, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );

        let sources =
            Sources::serving_crl(authority.crl_published_on_december(5, &[BILLING_SERIAL]));
        let validator = validator(&sources);
        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        sources.publish(Some(not_yet_in_force));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(61))
                .await,
            Err(CertificateTrustError::Revoked)
        );
    }

    #[tokio::test]
    async fn a_crl_dated_a_few_minutes_ahead_is_used() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_published_on_december(5, &[]));
        let anchors = [authority.anchor];
        let its_this_update = published_on(2026, 12, 5);

        assert_eq!(
            validator(&sources)
                .validate(&certificate, &anchors, its_this_update - Span::minutes(4))
                .await,
            Ok(())
        );
        assert_eq!(
            validator(&sources)
                .validate(&certificate, &anchors, its_this_update - Span::minutes(6))
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
    }

    #[tokio::test]
    async fn spec_2130_4_a_crl_above_the_size_limit_is_not_read() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let oversized = authority.crl_revoking_others(FIVE_MEBIBYTES / CRL_ENTRY_BYTES + 1);
        let within_the_limit = authority.crl_revoking_others(FIVE_MEBIBYTES / CRL_ENTRY_BYTES / 2);
        let anchors = [authority.anchor];
        assert!(
            (FIVE_MEBIBYTES + 1..FIVE_MEBIBYTES + 1024).contains(&oversized.len()),
            "{}",
            oversized.len()
        );

        assert_eq!(
            validator(&Sources::serving_crl(oversized))
                .validate(&certificate, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
        assert_eq!(
            validator(&Sources::serving_crl(within_the_limit))
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn spec_2130_2_a_certificate_the_responder_reports_revoked_is_refused() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor.clone()];

        let revoking = Sources::answering(responder(authority.signing_key(), Answer::revoked));
        assert_eq!(
            validator(&revoking)
                .validate(&certificate, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );

        let vouching = Sources::answering(responder(authority.signing_key(), Answer::good));
        assert_eq!(
            validator(&vouching)
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn an_answer_is_kept_until_its_next_update_at_most_an_hour() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), Answer::good));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for minutes in [0, 30, 59] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        mid_december() + Span::minutes(minutes)
                    )
                    .await,
                Ok(())
            );
        }
        assert_eq!(sources.posts(), 1);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(61))
                .await,
            Ok(())
        );
        assert_eq!(sources.posts(), 2);
    }

    #[tokio::test]
    async fn a_responder_that_does_not_answer_is_asked_again_only_after_half_a_minute() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let billing = authority.numbered("billing", BILLING_SERIAL);
        let payroll = authority.numbered("payroll", PAYROLL_SERIAL);
        let sources = Arc::new(Sources::default());
        let validator = validator(&sources);
        let anchors = [authority.anchor.clone()];

        for (certificate, seconds) in [(&billing, 0), (&billing, 10), (&payroll, 29)] {
            assert_eq!(
                validator
                    .validate(
                        certificate,
                        &anchors,
                        mid_december() + Span::seconds(seconds)
                    )
                    .await,
                Err(CertificateTrustError::RevocationStatusUnknown)
            );
        }
        assert_eq!(sources.posts(), 1);
        sources.answer_with(responder(authority.signing_key(), Answer::good));

        assert_eq!(
            validator
                .validate(&payroll, &anchors, mid_december() + Span::seconds(31))
                .await,
            Ok(())
        );
        assert_eq!(sources.posts(), 2);
    }

    #[tokio::test]
    async fn an_answer_that_proves_nothing_is_asked_for_again_only_after_half_a_minute() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let billing = authority.numbered("billing", BILLING_SERIAL);
        let payroll = authority.numbered("payroll", PAYROLL_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            response_status: OcspResponseStatus::TryLater,
            ..Answer::good()
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for (certificate, seconds, asked) in [
            (&billing, 0, 1),
            (&billing, 10, 1),
            (&payroll, 10, 2),
            (&billing, 31, 3),
        ] {
            assert_eq!(
                validator
                    .validate(
                        certificate,
                        &anchors,
                        mid_december() + Span::seconds(seconds)
                    )
                    .await,
                Err(CertificateTrustError::RevocationStatusUnknown)
            );
            assert_eq!(sources.posts(), asked, "after {seconds} seconds");
        }
    }

    #[tokio::test]
    async fn a_certificate_the_responder_does_not_know_is_asked_about_again_after_half_a_minute() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || {
            Answer::of(CertStatus::Unknown(Null))
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor.clone()];

        for seconds in [0, 10, 29] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        mid_december() + Span::seconds(seconds)
                    )
                    .await,
                Err(CertificateTrustError::RevocationStatusUnknown)
            );
        }
        assert_eq!(sources.posts(), 1);
        sources.answer_with(responder(authority.signing_key(), Answer::good));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::seconds(31))
                .await,
            Ok(())
        );
        assert_eq!(sources.posts(), 2);
    }

    #[tokio::test]
    async fn a_responder_that_stopped_answering_does_not_hide_an_answer_still_in_force() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let billing = authority.numbered("billing", BILLING_SERIAL);
        let payroll = authority.numbered("payroll", PAYROLL_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), Answer::good));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        assert_eq!(
            validator.validate(&billing, &anchors, mid_december()).await,
            Ok(())
        );
        sources.answer_with(Box::new(|_| Err(TransportError("unreachable"))));

        assert_eq!(
            validator
                .validate(&payroll, &anchors, mid_december() + Span::seconds(1))
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
        assert_eq!(
            validator
                .validate(&billing, &anchors, mid_december() + Span::seconds(2))
                .await,
            Ok(())
        );
        assert_eq!(sources.posts(), 2);
    }

    #[tokio::test]
    async fn requests_for_one_certificate_arriving_together_ask_the_responder_once() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), Answer::revoked));
        let held = Held::holding(&sources);
        let validator = WebpkiTrustValidator::new(Arc::clone(&held));
        let anchors = [authority.anchor];

        let mut first = pin!(validator.validate(&certificate, &anchors, mid_december()));
        let mut second = pin!(validator.validate(&certificate, &anchors, mid_december()));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(second.as_mut()).is_pending());
        held.let_through(EVERY_FETCH);

        assert_eq!(first.await, Err(CertificateTrustError::Revoked));
        assert_eq!(second.await, Err(CertificateTrustError::Revoked));
        assert_eq!(sources.posts(), 1);
    }

    #[tokio::test]
    async fn issue_2196_an_answer_to_another_request_is_an_unknown_status() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor.clone()];
        let echoing: fn() -> Answer = || Answer {
            nonce: Nonce::Echoed,
            ..Answer::good()
        };
        let replaying: fn() -> Answer = || Answer {
            nonce: Nonce::OfAnotherRequest,
            ..Answer::good()
        };

        for (answer, expected) in [
            (echoing, Ok(())),
            (
                replaying,
                Err(CertificateTrustError::RevocationStatusUnknown),
            ),
        ] {
            let sources = Sources::answering(responder(authority.signing_key(), answer));
            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, mid_december())
                    .await,
                expected
            );
        }
    }

    #[tokio::test]
    async fn issue_2196_two_requests_never_carry_the_same_nonce() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let sources = Sources::answering(Box::new({
            let seen = Arc::clone(&seen);
            let signer = authority.signing_key();
            move |request| {
                seen.lock().expect("lock").push(request.to_vec());
                Ok(Answer::good().signed_by(&signer, request))
            }
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for minutes in [0, 61] {
            let at = mid_december() + Span::minutes(minutes);
            assert_eq!(validator.validate(&certificate, &anchors, at).await, Ok(()));
        }

        let seen = seen.lock().expect("lock");
        assert_eq!(seen.len(), 2);
        assert_ne!(seen[0], seen[1]);
    }

    #[tokio::test]
    async fn issue_2196_an_answer_ten_days_old_is_an_unknown_status() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor.clone()];
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::days(9),
            next_update: Some(mid_december() + Span::days(20)),
            ..Answer::good()
        }));

        for (days, expected) in [
            (0, Ok(())),
            (1, Err(CertificateTrustError::RevocationStatusUnknown)),
        ] {
            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, mid_december() + Span::days(days))
                    .await,
                expected
            );
        }
    }

    #[tokio::test]
    async fn issue_2196_an_answer_is_never_kept_past_its_ten_days() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() + Span::seconds(30) - Span::days(10),
            next_update: Some(mid_december() - Span::seconds(30)),
            ..Answer::good()
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for (seconds, expected) in [
            (0, Ok(())),
            (31, Err(CertificateTrustError::RevocationStatusUnknown)),
        ] {
            let at = mid_december() + Span::seconds(seconds);
            assert_eq!(
                validator.validate(&certificate, &anchors, at).await,
                expected
            );
        }
    }

    #[tokio::test]
    async fn issue_2196_an_answer_accepted_past_its_next_update_is_kept_a_minute() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            next_update: Some(mid_december() - Span::seconds(30)),
            ..Answer::good()
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for (seconds, asked) in [(0, 1), (59, 1), (61, 2)] {
            let at = mid_december() + Span::seconds(seconds);
            assert_eq!(validator.validate(&certificate, &anchors, at).await, Ok(()));
            assert_eq!(sources.posts(), asked, "after {seconds} seconds");
        }
        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(5))
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
    }

    #[tokio::test]
    async fn a_newer_answer_replaces_the_one_in_use() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            next_update: Some(mid_december() + Span::minutes(10)),
            ..Answer::revoked()
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor.clone()];

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        sources.answer_with(responder(authority.signing_key(), || Answer {
            this_update: mid_december() + Span::minutes(5),
            ..Answer::good()
        }));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(11))
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn an_answer_past_its_next_update_gives_way_to_an_older_one_still_in_force() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::minutes(10),
            next_update: Some(mid_december() + Span::minutes(10)),
            ..Answer::good()
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor.clone()];

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.answer_with(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::minutes(20),
            ..Answer::revoked()
        }));

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(11))
                .await,
            Err(CertificateTrustError::Revoked)
        );
    }

    #[tokio::test]
    async fn an_answer_of_one_responder_is_not_reused_for_another() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), Answer::good));
        let validator = validator(&sources);

        assert_eq!(
            validator
                .validate(
                    &certificate,
                    std::slice::from_ref(&authority.anchor),
                    mid_december()
                )
                .await,
            Ok(())
        );
        sources.answer_with(responder(authority.signing_key(), Answer::revoked));
        let moved = authority.checking(None, Some("http://ocsp.example/replacement"));

        assert_eq!(
            validator
                .validate(&certificate, &[moved.anchor], mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!(sources.posts(), 2);
    }

    #[tokio::test]
    async fn a_delegated_responder_needs_the_ocsp_signing_usage() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor.clone()];
        let cases = [
            (
                ExtendedKeyUsagePurpose::OcspSigning,
                Err(CertificateTrustError::Revoked),
            ),
            (
                ExtendedKeyUsagePurpose::ClientAuth,
                Err(CertificateTrustError::RevocationStatusUnknown),
            ),
        ];

        for (usage, expected) in cases {
            let (key, delegate) = authority.delegate(usage);
            let sources = Sources::answering(Box::new(move |request| {
                let answer = Answer {
                    delegate: Some(delegate.clone()),
                    ..Answer::revoked()
                };
                Ok(answer.signed_by(&key, request))
            }));

            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, mid_december())
                    .await,
                expected
            );
        }
    }

    #[tokio::test]
    async fn an_answer_that_proves_nothing_is_an_unknown_status() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let stranger = new_authority("Stranger CA");
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor.clone()];

        let unsigned_by_the_issuer: Responder = responder(stranger.signing_key(), Answer::good);
        let about_another_certificate: Responder = responder(authority.signing_key(), || Answer {
            about_another_certificate: true,
            ..Answer::good()
        });
        let outdated: Responder = responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::days(9),
            next_update: Some(mid_december() - Span::days(2)),
            ..Answer::good()
        });
        let from_the_future: Responder = responder(authority.signing_key(), || Answer {
            this_update: mid_december() + Span::hours(2),
            ..Answer::good()
        });
        let old_without_next_update: Responder = responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::days(3),
            next_update: None,
            ..Answer::good()
        });
        let refused_by_the_responder: Responder = responder(authority.signing_key(), || Answer {
            response_status: OcspResponseStatus::TryLater,
            ..Answer::good()
        });
        let unknown_to_the_responder: Responder = responder(authority.signing_key(), || {
            Answer::of(CertStatus::Unknown(Null))
        });
        let garbage: Responder = Box::new(|_| Ok(b"not ocsp".to_vec()));

        for (case, responder) in [
            ("signed by a stranger", unsigned_by_the_issuer),
            ("about another certificate", about_another_certificate),
            ("outdated", outdated),
            ("from the future", from_the_future),
            ("old without next update", old_without_next_update),
            ("refused by the responder", refused_by_the_responder),
            ("unknown to the responder", unknown_to_the_responder),
            ("garbage", garbage),
        ] {
            let sources = Sources::answering(responder);

            assert_eq!(
                validator(&sources)
                    .validate(&certificate, &anchors, mid_december())
                    .await,
                Err(CertificateTrustError::RevocationStatusUnknown),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn a_recent_answer_without_next_update_is_accepted() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::minutes(10),
            next_update: None,
            ..Answer::good()
        }));

        assert_eq!(
            validator(&sources)
                .validate(&certificate, &[authority.anchor], mid_december())
                .await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn an_old_answer_without_next_update_is_an_unknown_status() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::hours(2),
            next_update: None,
            ..Answer::good()
        }));

        assert_eq!(
            validator(&sources)
                .validate(&certificate, &[authority.anchor], mid_december())
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
    }

    #[tokio::test]
    async fn the_crl_answers_when_the_responder_does_not() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[BILLING_SERIAL]));

        assert_eq!(
            validator(&sources)
                .validate(&certificate, &[authority.anchor], mid_december())
                .await,
            Err(CertificateTrustError::Revoked)
        );
        assert_eq!((sources.posts(), sources.gets()), (1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_crl_that_fails_slowly_is_left_alone_from_the_moment_it_failed() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Arc::new(Sources::default());
        let validator = WebpkiTrustValidator::new(Slow::taking(&sources, TEN_SECONDS));
        let anchors = [authority.anchor];

        for (seconds, fetches) in [(0, 1), (35, 1), (41, 2)] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        mid_december() + Span::seconds(seconds)
                    )
                    .await,
                Err(CertificateTrustError::RevocationStatusUnknown)
            );
            assert_eq!(sources.gets(), fetches, "after {seconds} seconds");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_responder_that_fails_slowly_is_left_alone_from_the_moment_it_failed() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let anchors = [authority.anchor.clone()];
        let silent: fn() -> Option<Responder> = || None;
        let try_later: fn() -> Option<Responder> = || {
            Some(Box::new(|_| {
                Ok(OcspResponse {
                    response_status: OcspResponseStatus::TryLater,
                    response_bytes: None,
                }
                .to_der()
                .expect("encode response"))
            }))
        };

        for responder in [silent, try_later] {
            let sources = Arc::new(Sources::default());
            *sources.responder.lock().expect("lock") = responder();
            let validator = WebpkiTrustValidator::new(Slow::taking(&sources, TEN_SECONDS));

            for (seconds, requests) in [(0, 1), (35, 1), (41, 2)] {
                assert_eq!(
                    validator
                        .validate(
                            &certificate,
                            &anchors,
                            mid_december() + Span::seconds(seconds)
                        )
                        .await,
                    Err(CertificateTrustError::RevocationStatusUnknown)
                );
                assert_eq!(sources.posts(), requests, "after {seconds} seconds");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_crl_that_expires_while_its_refresh_fails_is_not_used() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december_days(1, 11, &[]));
        let validator = WebpkiTrustValidator::new(Slow::taking(&sources, TEN_SECONDS));
        let anchors = [authority.anchor];
        let five_seconds_before_it_expires = published_on(2026, 12, 11) - Span::seconds(5);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december())
                .await,
            Ok(())
        );
        sources.publish(None);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, five_seconds_before_it_expires)
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_ages_out_while_it_travels_is_an_unknown_status() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::minutes(60) + Span::seconds(5),
            next_update: None,
            ..Answer::good()
        }));
        let validator = WebpkiTrustValidator::new(Slow::taking(&sources, TEN_SECONDS));

        assert_eq!(
            validator
                .validate(&certificate, &[authority.anchor], mid_december())
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
    }

    #[tokio::test]
    async fn an_answer_without_next_update_is_not_used_once_it_is_an_hour_old() {
        let authority = new_authority("Example CA").checking(None, Some(OCSP_URL));
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::answering(responder(authority.signing_key(), || Answer {
            this_update: mid_december() - Span::minutes(58),
            next_update: None,
            ..Answer::good()
        }));
        let validator = validator(&sources);
        let anchors = [authority.anchor];

        for minutes in [0, 1] {
            assert_eq!(
                validator
                    .validate(
                        &certificate,
                        &anchors,
                        mid_december() + Span::minutes(minutes)
                    )
                    .await,
                Ok(())
            );
        }
        assert_eq!(sources.posts(), 1);

        assert_eq!(
            validator
                .validate(&certificate, &anchors, mid_december() + Span::minutes(3))
                .await,
            Err(CertificateTrustError::RevocationStatusUnknown)
        );
        assert_eq!(sources.posts(), 2);
    }

    #[tokio::test]
    async fn a_full_answer_cache_gives_up_the_answer_that_ends_first() {
        let authority = new_authority("Example CA");
        let sources = Sources::answering(responder(authority.signing_key(), Answer::good));
        let cache = OcspCache::holding(2);
        let certificates = [
            authority.numbered("billing", BILLING_SERIAL),
            authority.numbered("payroll", PAYROLL_SERIAL),
            authority.numbered("ledger", FIRST_OTHER_SERIAL),
        ];
        let status = async |certificate: &ClientCertificate, minutes: i64| {
            cache
                .status(
                    &sources,
                    OCSP_URL,
                    &authority.anchor.certificate_der,
                    certificate.der(),
                    Clock::starting_at(mid_december() + Span::minutes(minutes)),
                )
                .await
        };

        for (minutes, certificate) in (0..).zip(&certificates) {
            assert_eq!(status(certificate, minutes).await, RevocationStatus::Good);
        }
        assert_eq!(sources.posts(), 3);

        assert_eq!(status(&certificates[1], 3).await, RevocationStatus::Good);
        assert_eq!(status(&certificates[2], 3).await, RevocationStatus::Good);
        assert_eq!(sources.posts(), 3);
        assert_eq!(status(&certificates[0], 3).await, RevocationStatus::Good);
        assert_eq!(sources.posts(), 4);
    }

    #[tokio::test]
    async fn anchors_that_apply_together_are_checked_at_the_same_time() {
        let authority = new_authority("Example CA").checking(Some(CRL_URL), None);
        let certificate = authority.numbered("billing", BILLING_SERIAL);
        let sources = Sources::serving_crl(authority.crl_of_december(&[]));
        let held = Held::holding(&sources);
        let validator = WebpkiTrustValidator::new(Arc::clone(&held));
        let mut renewed = authority.renewed();
        renewed.revocation.crl_url = Some("http://pki.example/renewed.crl".to_string());
        let anchors = [authority.anchor.clone(), renewed];

        let mut checking = pin!(validator.validate(&certificate, &anchors, mid_december()));
        assert!(poll!(checking.as_mut()).is_pending());
        assert_eq!(held.started(), 2);
        held.let_through(EVERY_FETCH);

        assert_eq!(checking.await, Ok(()));
    }
}
