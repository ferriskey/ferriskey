use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use der::asn1::{Any, AnyRef, BitStringRef, ObjectIdentifier, OctetString};
use der::{Decode, Encode, Sequence, Tag};
use rand::RngExt;
use rustls_pki_types::{CertificateDer, SubjectPublicKeyInfoDer, UnixTime};
use sha1::{Digest, Sha1};
use tracing::warn;
use webpki::{
    ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, RawPublicKeyEntity, anchor_from_trusted_cert,
};
use x509_cert::Certificate;
use x509_cert::ext::Extension;
use x509_cert::spki::AlgorithmIdentifierOwned;
use x509_ocsp::{
    CertId, CertStatus, OcspGeneralizedTime, OcspRequest, OcspResponse, OcspResponseStatus,
    Request, ResponseData, SingleResponse, TbsRequest, Version,
};

use super::attempts::{Failures, Turns};
use super::transport::RevocationTransport;
use super::{CLOCK_SKEW_MINUTES, Clock, RevocationStatus, without_query};

pub(crate) const MAX_OCSP_BYTES: usize = 64 * 1024;

const SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
const BASIC_RESPONSE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1.1");
const NONCE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1.2");
const NONCE_BYTES: usize = 32;
const EKU_OCSP_SIGNING: &[u8] = &[43, 6, 1, 5, 5, 7, 3, 9];
const CACHED_FOR_AT_MOST_MINUTES: i64 = 60;
const CACHED_WITHOUT_NEXT_UPDATE_MINUTES: i64 = 5;
const ACCEPTED_AGE_WITHOUT_NEXT_UPDATE_MINUTES: i64 = 60;
const CACHED_PAST_NEXT_UPDATE_MINUTES: i64 = 1;
/// The longest an answer lives under the baseline requirements of the CA/Browser Forum.
const ACCEPTED_AGE_DAYS: i64 = 10;
const MAX_CACHED_VERDICTS: usize = 10_000;

#[derive(Sequence)]
struct SignedResponse<'a> {
    tbs_response_data: AnyRef<'a>,
    signature_algorithm: AlgorithmIdentifierOwned,
    signature: BitStringRef<'a>,
    #[asn1(context_specific = "0", optional = "true", tag_mode = "EXPLICIT")]
    certs: Option<Vec<AnyRef<'a>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) status: RevocationStatus,
    pub(crate) valid_until: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Asked {
    responder: String,
    certificate: Vec<u8>,
}

pub(crate) struct OcspQuery {
    cert_id: CertId,
    certificate: Vec<u8>,
    request: Vec<u8>,
    nonce: OctetString,
    issuer_key: Vec<u8>,
}

impl OcspQuery {
    pub(crate) fn new(issuer_der: &[u8], certificate_der: &[u8]) -> Option<Self> {
        let issuer = Certificate::from_der(issuer_der).ok()?.tbs_certificate;
        let certificate = Certificate::from_der(certificate_der).ok()?.tbs_certificate;
        let issuer_name = issuer.subject.to_der().ok()?;
        let issuer_key = issuer
            .subject_public_key_info
            .subject_public_key
            .raw_bytes();

        let cert_id = CertId {
            hash_algorithm: AlgorithmIdentifierOwned {
                oid: SHA1,
                parameters: Some(Any::new(Tag::Null, Vec::new()).ok()?),
            },
            issuer_name_hash: OctetString::new(Sha1::digest(&issuer_name).to_vec()).ok()?,
            issuer_key_hash: OctetString::new(Sha1::digest(issuer_key).to_vec()).ok()?,
            serial_number: certificate.serial_number,
        };
        let nonce = rand::rng().random::<[u8; NONCE_BYTES]>();
        let nonce = OctetString::new(OctetString::new(nonce).ok()?.to_der().ok()?).ok()?;
        let request = OcspRequest {
            tbs_request: TbsRequest {
                version: Version::V1,
                requestor_name: None,
                request_list: vec![Request {
                    req_cert: cert_id.clone(),
                    single_request_extensions: None,
                }],
                request_extensions: Some(vec![Extension {
                    extn_id: NONCE,
                    critical: false,
                    extn_value: nonce.clone(),
                }]),
            },
            optional_signature: None,
        }
        .to_der()
        .ok()?;

        Some(Self {
            certificate: cert_id.to_der().ok()?,
            cert_id,
            request,
            nonce,
            issuer_key: issuer.subject_public_key_info.to_der().ok()?,
        })
    }

    pub(crate) fn request(&self) -> &[u8] {
        &self.request
    }

    /// An answer signed in advance carries no nonce, and most responders sign in advance.
    fn is_answered_by(&self, data: &ResponseData) -> bool {
        data.response_extensions
            .iter()
            .flatten()
            .filter(|extension| extension.extn_id == NONCE)
            .all(|extension| extension.extn_value == self.nonce)
    }

    fn names(&self, answered: &CertId) -> bool {
        answered.hash_algorithm.oid == self.cert_id.hash_algorithm.oid
            && answered.issuer_name_hash == self.cert_id.issuer_name_hash
            && answered.issuer_key_hash == self.cert_id.issuer_key_hash
            && answered.serial_number == self.cert_id.serial_number
    }
}

fn unix_time(at: DateTime<Utc>) -> UnixTime {
    let seconds = u64::try_from(at.timestamp()).unwrap_or(0);
    UnixTime::since_unix_epoch(std::time::Duration::from_secs(seconds))
}

fn instant(time: &OcspGeneralizedTime) -> Option<DateTime<Utc>> {
    let seconds = i64::try_from(time.0.to_unix_duration().as_secs()).ok()?;
    DateTime::from_timestamp(seconds, 0)
}

fn signed_by_the_issuer_or_its_delegate(
    signed: &SignedResponse<'_>,
    message: &[u8],
    query: &OcspQuery,
    issuer_der: &[u8],
    at: DateTime<Utc>,
) -> bool {
    let Ok(algorithm) = signed.signature_algorithm.to_der() else {
        return false;
    };
    let Ok(algorithm) = AnyRef::from_der(&algorithm) else {
        return false;
    };
    let signature = signed.signature.raw_bytes();
    let algorithms = || {
        ALL_VERIFICATION_ALGS
            .iter()
            .copied()
            .filter(|candidate| candidate.signature_alg_id().as_ref() == algorithm.value())
    };

    let issuer_key = SubjectPublicKeyInfoDer::from(query.issuer_key.as_slice());
    let by_the_issuer = RawPublicKeyEntity::try_from(&issuer_key).is_ok_and(|issuer| {
        algorithms().any(|algorithm| {
            issuer
                .verify_signature(algorithm, message, signature)
                .is_ok()
        })
    });
    if by_the_issuer {
        return true;
    }

    let issuer = CertificateDer::from(issuer_der);
    let Ok(anchor) = anchor_from_trusted_cert(&issuer) else {
        return false;
    };
    let anchors = [anchor];

    signed.certs.iter().flatten().any(|delegate| {
        let Ok(delegate) = delegate.to_der() else {
            return false;
        };
        let delegate = CertificateDer::from(delegate.as_slice());

        EndEntityCert::try_from(&delegate).is_ok_and(|delegate| {
            delegate
                .verify_for_usage(
                    ALL_VERIFICATION_ALGS,
                    &anchors,
                    &[],
                    unix_time(at),
                    KeyUsage::required(EKU_OCSP_SIGNING),
                    None,
                    None,
                )
                .is_ok()
                && algorithms().any(|algorithm| {
                    delegate
                        .verify_signature(algorithm, message, signature)
                        .is_ok()
                })
        })
    })
}

fn verdict(answer: &SingleResponse, at: DateTime<Utc>) -> Option<Verdict> {
    let skew = Duration::minutes(CLOCK_SKEW_MINUTES);
    let this_update = instant(&answer.this_update)?;
    let too_old_at = this_update + Duration::days(ACCEPTED_AGE_DAYS);
    if this_update > at + skew || at >= too_old_at {
        return None;
    }

    let valid_until = match &answer.next_update {
        Some(next_update) => {
            let next_update = instant(next_update)?;
            if at >= next_update + skew {
                return None;
            }
            match at < next_update {
                true => next_update
                    .min(too_old_at)
                    .min(at + Duration::minutes(CACHED_FOR_AT_MOST_MINUTES)),
                false => (next_update + skew)
                    .min(at + Duration::minutes(CACHED_PAST_NEXT_UPDATE_MINUTES)),
            }
        }
        None => {
            if this_update < at - Duration::minutes(ACCEPTED_AGE_WITHOUT_NEXT_UPDATE_MINUTES) {
                return None;
            }
            let too_old_at =
                this_update + Duration::minutes(ACCEPTED_AGE_WITHOUT_NEXT_UPDATE_MINUTES);
            too_old_at.min(at + Duration::minutes(CACHED_WITHOUT_NEXT_UPDATE_MINUTES))
        }
    };

    let status = match answer.cert_status {
        CertStatus::Good(_) => RevocationStatus::Good,
        CertStatus::Revoked(_) => RevocationStatus::Revoked,
        CertStatus::Unknown(_) => RevocationStatus::Unknown,
    };

    Some(Verdict {
        status,
        valid_until,
    })
}

pub(crate) fn read_response(
    body: &[u8],
    query: &OcspQuery,
    issuer_der: &[u8],
    at: DateTime<Utc>,
) -> Option<Verdict> {
    let response = OcspResponse::from_der(body).ok()?;
    if response.response_status != OcspResponseStatus::Successful {
        return None;
    }
    let bytes = response.response_bytes?;
    if bytes.response_type != BASIC_RESPONSE {
        return None;
    }

    let signed = SignedResponse::from_der(bytes.response.as_bytes()).ok()?;
    let signed_data = signed.tbs_response_data.to_der().ok()?;
    if !signed_by_the_issuer_or_its_delegate(&signed, &signed_data, query, issuer_der, at) {
        return None;
    }

    let data = ResponseData::from_der(&signed_data).ok()?;
    if !query.is_answered_by(&data) {
        return None;
    }
    let answer = data
        .responses
        .iter()
        .find(|answer| query.names(&answer.cert_id))?;

    verdict(answer, at)
}

#[derive(Debug)]
pub(crate) struct OcspCache {
    verdicts: Mutex<HashMap<Asked, Verdict>>,
    capacity: usize,
    silent: Failures<String>,
    unanswered: Failures<Asked>,
    asking: Turns<Asked>,
}

impl Default for OcspCache {
    fn default() -> Self {
        Self::holding(MAX_CACHED_VERDICTS)
    }
}

impl OcspCache {
    pub(crate) fn holding(capacity: usize) -> Self {
        Self {
            verdicts: Mutex::new(HashMap::new()),
            capacity,
            silent: Failures::default(),
            unanswered: Failures::default(),
            asking: Turns::default(),
        }
    }

    fn cached(&self, asked: &Asked, at: DateTime<Utc>) -> Option<RevocationStatus> {
        self.verdicts
            .lock()
            .ok()?
            .get(asked)
            .filter(|verdict| at < verdict.valid_until)
            .map(|verdict| verdict.status)
    }

    fn known(&self, asked: &Asked, at: DateTime<Utc>) -> Option<RevocationStatus> {
        self.cached(asked, at).or_else(|| {
            let left_alone =
                self.silent.holds(&asked.responder, at) || self.unanswered.holds(asked, at);
            left_alone.then_some(RevocationStatus::Unknown)
        })
    }

    fn keep(&self, asked: Asked, verdict: Verdict, at: DateTime<Utc>) -> RevocationStatus {
        if let Ok(mut verdicts) = self.verdicts.lock() {
            if !verdicts.contains_key(&asked) && verdicts.len() >= self.capacity {
                verdicts.retain(|_, kept| at < kept.valid_until);
            }
            if !verdicts.contains_key(&asked) && verdicts.len() >= self.capacity {
                let soonest_over = verdicts
                    .iter()
                    .min_by_key(|(_, kept)| kept.valid_until)
                    .map(|(asked, _)| asked.clone());
                if let Some(soonest_over) = soonest_over {
                    verdicts.remove(&soonest_over);
                }
            }
            verdicts.insert(asked, verdict);
        }

        verdict.status
    }

    pub(crate) async fn status<H: RevocationTransport>(
        &self,
        transport: &H,
        url: &str,
        issuer_der: &[u8],
        certificate_der: &[u8],
        clock: Clock,
    ) -> RevocationStatus {
        let Some(query) = OcspQuery::new(issuer_der, certificate_der) else {
            return RevocationStatus::Unknown;
        };
        let asked = Asked {
            responder: url.to_string(),
            certificate: query.certificate.clone(),
        };
        if let Some(status) = self.known(&asked, clock.now()) {
            return status;
        }

        let turn = self.asking.of(&asked);
        let _alone = turn.lock().await;
        if let Some(status) = self.known(&asked, clock.now()) {
            return status;
        }

        let answered = transport
            .post(url, query.request().to_vec(), MAX_OCSP_BYTES)
            .await;
        let now = clock.now();
        let body = match answered {
            Ok(body) => body,
            Err(error) => {
                warn!(ocsp.url = without_query(url), %error, "the ocsp responder did not answer");
                self.silent.remember(asked.responder, now);
                return RevocationStatus::Unknown;
            }
        };

        let settled = read_response(&body, &query, issuer_der, now)
            .filter(|verdict| verdict.status != RevocationStatus::Unknown);

        match settled {
            Some(verdict) => self.keep(asked, verdict, now),
            None => {
                warn!(
                    ocsp.url = without_query(url),
                    "the ocsp answer gave no status"
                );
                self.unanswered.remember(asked, now);
                RevocationStatus::Unknown
            }
        }
    }
}
