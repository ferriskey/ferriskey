use ferriskey_domain::authentication::assurance::LevelOfAssurance;
use ferriskey_domain::user::entities::RequiredAction;
use ferriskey_domain::{realm::RealmSetting, role::entities::Role};

/// Returns `true` when the user is subject to MFA enforcement.
///
/// A user must use MFA when:
/// - the realm-level `require_mfa` flag is set, OR
/// - any of their assigned roles has `require_mfa` set.
pub fn user_requires_mfa(settings: Option<&RealmSetting>, roles: &[Role]) -> bool {
    settings.is_some_and(|s| s.require_mfa) || roles.iter().any(|r| r.require_mfa)
}

/// Given that the user is subject to MFA enforcement, decide the next action.
///
/// - If the user has **no** MFA credential yet → inject `ConfigureOtp` so the
///   login flow blocks until the user sets up an authenticator.
/// - If they already have an MFA credential the existing OTP-challenge gate in
///   `determine_next_step` handles prompting for the code; return `None` here.
pub fn required_action_for_mfa(has_mfa_credential: bool) -> Option<RequiredAction> {
    if has_mfa_credential {
        None
    } else {
        Some(RequiredAction::ConfigureOtp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingAuthStep {
    RequiredActions(Vec<RequiredAction>),
    OtpChallenge,
}

/// `requested_level` is the level the client asked this login to reach: a
/// multi-factor request holds the user to MFA like the realm or a role would.
pub fn pending_auth_step(
    persisted_actions: &[RequiredAction],
    settings: Option<&RealmSetting>,
    roles: &[Role],
    has_otp_credential: bool,
    has_temporary_password: bool,
    requested_level: Option<LevelOfAssurance>,
) -> Option<PendingAuthStep> {
    let mut effective = persisted_actions.to_vec();

    if has_temporary_password && !effective.contains(&RequiredAction::UpdatePassword) {
        effective.push(RequiredAction::UpdatePassword);
    }

    let mfa_required = user_requires_mfa(settings, roles)
        || requested_level == Some(LevelOfAssurance::MultiFactor);

    if !has_temporary_password
        && mfa_required
        && let Some(action) = required_action_for_mfa(has_otp_credential)
        && !effective.contains(&action)
    {
        effective.push(action);
    }

    if !effective.is_empty() {
        return Some(PendingAuthStep::RequiredActions(effective));
    }

    if has_otp_credential {
        return Some(PendingAuthStep::OtpChallenge);
    }

    None
}

/// The step a login still owes once its factors reach `reached`. An OTP holder
/// answers the challenge before anything else, and stops owing it when the
/// login is multi-factor.
pub fn step_owed_at(
    pending: Option<PendingAuthStep>,
    has_otp_credential: bool,
    reached: Option<LevelOfAssurance>,
) -> Option<PendingAuthStep> {
    let multi_factor = reached == Some(LevelOfAssurance::MultiFactor);

    match pending {
        _ if has_otp_credential && !multi_factor => Some(PendingAuthStep::OtpChallenge),
        Some(PendingAuthStep::OtpChallenge) => None,
        other => other,
    }
}

/// Whether a session that recorded its factors holds none an OTP holder owes.
/// A session opened before factors were recorded has no level and passes.
pub fn session_lacks_second_factor(
    has_otp_credential: bool,
    session_level: Option<LevelOfAssurance>,
) -> bool {
    has_otp_credential
        && matches!(
            session_level,
            Some(LevelOfAssurance::EmailLink | LevelOfAssurance::SingleFactor)
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ferriskey_domain::{
        realm::{RealmId, RealmSetting},
        role::entities::Role,
    };
    use uuid::Uuid;

    fn make_realm_setting(require_mfa: bool) -> RealmSetting {
        let id = RealmId::new(Uuid::new_v4());
        let mut s = RealmSetting::new(id, None);
        s.require_mfa = require_mfa;
        s
    }

    fn make_role(require_mfa: bool) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "test".to_string(),
            description: None,
            permissions: vec![],
            realm_id: RealmId::new(Uuid::new_v4()),
            client_id: None,
            client: None,
            require_mfa,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn realm_require_mfa_true_triggers_enforcement() {
        let settings = make_realm_setting(true);
        assert!(user_requires_mfa(Some(&settings), &[]));
    }

    #[test]
    fn role_require_mfa_true_triggers_enforcement() {
        let settings = make_realm_setting(false);
        let role = make_role(true);
        assert!(user_requires_mfa(Some(&settings), &[role]));
    }

    #[test]
    fn both_false_no_enforcement() {
        let settings = make_realm_setting(false);
        let role = make_role(false);
        assert!(!user_requires_mfa(Some(&settings), &[role]));
    }

    #[test]
    fn no_settings_no_enforcement() {
        let role = make_role(false);
        assert!(!user_requires_mfa(None, &[role]));
    }

    #[test]
    fn no_settings_role_requires_mfa() {
        let role = make_role(true);
        assert!(user_requires_mfa(None, &[role]));
    }

    #[test]
    fn no_mfa_credential_returns_configure_otp() {
        let action = required_action_for_mfa(false);
        assert_eq!(action, Some(RequiredAction::ConfigureOtp));
    }

    #[test]
    fn has_mfa_credential_returns_none() {
        let action = required_action_for_mfa(true);
        assert_eq!(action, None);
    }

    #[test]
    fn no_pending_step_for_a_plain_user() {
        let settings = make_realm_setting(false);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(&[], Some(&settings), &[role], false, false, None),
            None
        );
    }

    #[test]
    fn an_otp_credential_alone_demands_a_challenge() {
        let settings = make_realm_setting(false);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(&[], Some(&settings), &[role], true, false, None),
            Some(PendingAuthStep::OtpChallenge)
        );
    }

    #[test]
    fn a_persisted_action_outranks_the_otp_challenge() {
        let settings = make_realm_setting(false);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(
                &[RequiredAction::UpdatePassword],
                Some(&settings),
                &[role],
                true,
                false,
                None
            ),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::UpdatePassword
            ]))
        );
    }

    #[test]
    fn realm_level_mfa_without_a_credential_demands_enrolment() {
        let settings = make_realm_setting(true);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(&[], Some(&settings), &[role], false, false, None),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::ConfigureOtp
            ]))
        );
    }

    #[test]
    fn a_multi_factor_request_demands_enrolment_like_a_realm_policy() {
        let settings = make_realm_setting(false);
        assert_eq!(
            pending_auth_step(
                &[],
                Some(&settings),
                &[],
                false,
                false,
                Some(LevelOfAssurance::MultiFactor)
            ),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::ConfigureOtp
            ]))
        );
    }

    #[test]
    fn a_single_factor_request_adds_no_step() {
        let settings = make_realm_setting(false);
        assert_eq!(
            pending_auth_step(
                &[],
                Some(&settings),
                &[],
                false,
                false,
                Some(LevelOfAssurance::SingleFactor)
            ),
            None
        );
    }

    #[test]
    fn role_level_mfa_without_a_credential_demands_enrolment() {
        let settings = make_realm_setting(false);
        let role = make_role(true);
        assert_eq!(
            pending_auth_step(&[], Some(&settings), &[role], false, false, None),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::ConfigureOtp
            ]))
        );
    }

    #[test]
    fn a_temporary_password_is_settled_before_mfa_enrolment() {
        let settings = make_realm_setting(true);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(
                &[RequiredAction::UpdatePassword],
                Some(&settings),
                &[role],
                false,
                true,
                None
            ),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::UpdatePassword
            ]))
        );
    }

    #[test]
    fn enrolment_is_not_demanded_twice() {
        let settings = make_realm_setting(true);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(
                &[RequiredAction::ConfigureOtp],
                Some(&settings),
                &[role],
                false,
                false,
                None
            ),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::ConfigureOtp
            ]))
        );
    }

    #[test]
    fn a_realm_without_settings_still_honours_role_level_mfa() {
        let role = make_role(true);
        assert_eq!(
            pending_auth_step(&[], None, &[role], false, false, None),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::ConfigureOtp
            ]))
        );
    }

    #[test]
    fn a_temporary_password_is_owed_even_when_nothing_was_persisted() {
        let settings = make_realm_setting(false);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(&[], Some(&settings), &[role], false, true, None),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::UpdatePassword
            ]))
        );
    }

    #[test]
    fn a_temporary_password_is_not_owed_twice() {
        let settings = make_realm_setting(false);
        let role = make_role(false);
        assert_eq!(
            pending_auth_step(
                &[RequiredAction::UpdatePassword],
                Some(&settings),
                &[role],
                false,
                true,
                None
            ),
            Some(PendingAuthStep::RequiredActions(vec![
                RequiredAction::UpdatePassword
            ]))
        );
    }

    #[test]
    fn an_otp_holder_owes_the_challenge_after_a_single_factor() {
        assert_eq!(
            step_owed_at(
                Some(PendingAuthStep::OtpChallenge),
                true,
                Some(LevelOfAssurance::SingleFactor)
            ),
            Some(PendingAuthStep::OtpChallenge)
        );
    }

    #[test]
    fn an_otp_holder_answers_the_challenge_before_a_required_action() {
        assert_eq!(
            step_owed_at(
                Some(PendingAuthStep::RequiredActions(vec![
                    RequiredAction::UpdatePassword
                ])),
                true,
                Some(LevelOfAssurance::SingleFactor)
            ),
            Some(PendingAuthStep::OtpChallenge)
        );
    }

    #[test]
    fn an_otp_holder_owes_the_challenge_when_no_factor_was_recorded() {
        assert_eq!(
            step_owed_at(Some(PendingAuthStep::OtpChallenge), true, None),
            Some(PendingAuthStep::OtpChallenge)
        );
    }

    #[test]
    fn a_multi_factor_login_no_longer_owes_the_challenge() {
        assert_eq!(
            step_owed_at(
                Some(PendingAuthStep::OtpChallenge),
                true,
                Some(LevelOfAssurance::MultiFactor)
            ),
            None
        );
    }

    #[test]
    fn a_multi_factor_login_still_owes_its_required_actions() {
        let actions = PendingAuthStep::RequiredActions(vec![RequiredAction::VerifyEmail]);

        assert_eq!(
            step_owed_at(
                Some(actions.clone()),
                true,
                Some(LevelOfAssurance::MultiFactor)
            ),
            Some(actions)
        );
    }

    #[test]
    fn an_account_without_otp_owes_only_what_the_policy_asks() {
        let enrolment = PendingAuthStep::RequiredActions(vec![RequiredAction::ConfigureOtp]);

        assert_eq!(
            step_owed_at(
                Some(enrolment.clone()),
                false,
                Some(LevelOfAssurance::SingleFactor)
            ),
            Some(enrolment)
        );
        assert_eq!(
            step_owed_at(None, false, Some(LevelOfAssurance::SingleFactor)),
            None
        );
    }

    #[test]
    fn a_single_factor_session_lacks_the_second_factor_of_an_otp_holder() {
        assert!(session_lacks_second_factor(
            true,
            Some(LevelOfAssurance::SingleFactor)
        ));
        assert!(session_lacks_second_factor(
            true,
            Some(LevelOfAssurance::EmailLink)
        ));
    }

    #[test]
    fn a_session_is_enough_when_it_is_multi_factor_or_the_account_has_no_otp() {
        assert!(!session_lacks_second_factor(
            true,
            Some(LevelOfAssurance::MultiFactor)
        ));
        assert!(!session_lacks_second_factor(
            false,
            Some(LevelOfAssurance::SingleFactor)
        ));
    }

    #[test]
    fn a_session_that_recorded_no_factor_is_not_judged() {
        assert!(!session_lacks_second_factor(true, None));
    }
}
