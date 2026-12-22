use crate::{
    ApplicationService,
    domain::{
        authentication::{
            entities::{
                AuthInput, AuthOutput, AuthenticateInput, AuthenticateOutput,
                AuthorizeRequestInput, AuthorizeRequestOutput, ExchangeTokenInput,
                IdentifyLoginInput, IdentifyLoginOutput, JwtToken, TokenIntrospectionResponse,
            },
            ports::{AuthService, LoginActionGrant, SessionOrigin},
            value_objects::{
                EndSessionInput, EndSessionOutput, GenerateTokensForUserInput, GetUserInfoInput,
                Identity, IntrospectTokenInput, RegisterUserInput, RegisterUserOutput,
                RegisterUserUrlContext, RevokeTokenInput, UserInfoResponse,
            },
        },
        common::entities::app_errors::CoreError,
        jwt::entities::{JwkKey, JwtClaim},
        user::entities::User,
    },
};

impl AuthService for ApplicationService {
    async fn auth(&self, input: AuthInput) -> Result<AuthOutput, CoreError> {
        self.auth_service.auth(input).await
    }

    async fn authenticate(
        &self,
        input: AuthenticateInput,
    ) -> Result<AuthenticateOutput, CoreError> {
        self.auth_service.authenticate(input).await
    }

    async fn authenticate_from(
        &self,
        input: AuthenticateInput,
        origin: SessionOrigin,
    ) -> Result<AuthenticateOutput, CoreError> {
        self.auth_service.authenticate_from(input, origin).await
    }

    async fn identify_login(
        &self,
        input: IdentifyLoginInput,
    ) -> Result<IdentifyLoginOutput, CoreError> {
        self.auth_service.identify_login(input).await
    }

    async fn authorize_request(
        &self,
        input: AuthorizeRequestInput,
    ) -> Result<AuthorizeRequestOutput, CoreError> {
        self.auth_service.authorize_request(input).await
    }

    async fn authorize_login_action_request(
        &self,
        input: AuthorizeRequestInput,
    ) -> Result<LoginActionGrant, CoreError> {
        self.auth_service
            .authorize_login_action_request(input)
            .await
    }

    async fn issue_follow_up_login_action_token(
        &self,
        previous: JwtClaim,
        second_factor_verified: bool,
    ) -> Result<String, CoreError> {
        self.auth_service
            .issue_follow_up_login_action_token(previous, second_factor_verified)
            .await
    }

    async fn exchange_token(&self, input: ExchangeTokenInput) -> Result<JwtToken, CoreError> {
        self.auth_service.exchange_token(input).await
    }

    async fn get_certs(&self, realm_name: String) -> Result<Vec<JwkKey>, CoreError> {
        self.auth_service.get_certs(realm_name).await
    }

    async fn register_user(
        &self,
        url_context: RegisterUserUrlContext,
        input: RegisterUserInput,
    ) -> Result<RegisterUserOutput, CoreError> {
        self.auth_service.register_user(url_context, input).await
    }

    async fn get_userinfo(
        &self,
        identity: Identity,
        input: GetUserInfoInput,
    ) -> Result<UserInfoResponse, CoreError> {
        self.auth_service.get_userinfo(identity, input).await
    }

    async fn introspect_token(
        &self,
        input: IntrospectTokenInput,
    ) -> Result<TokenIntrospectionResponse, CoreError> {
        self.auth_service.introspect_token(input).await
    }

    async fn revoke_token(&self, input: RevokeTokenInput) -> Result<(), CoreError> {
        self.auth_service.revoke_token(input).await
    }

    async fn end_session(&self, input: EndSessionInput) -> Result<EndSessionOutput, CoreError> {
        self.auth_service.end_session(input).await
    }

    async fn generate_tokens_for_user(
        &self,
        input: GenerateTokensForUserInput,
    ) -> Result<JwtToken, CoreError> {
        self.auth_service.generate_tokens_for_user(input).await
    }

    async fn remember_reauthentication(
        &self,
        realm_name: String,
        session_code: uuid::Uuid,
        cookie: String,
    ) -> Result<bool, CoreError> {
        self.auth_service
            .remember_reauthentication(realm_name, session_code, cookie)
            .await
    }

    async fn resolve_sso_user(
        &self,
        realm_name: String,
        cookie: String,
    ) -> Result<User, CoreError> {
        self.auth_service.resolve_sso_user(realm_name, cookie).await
    }
}
