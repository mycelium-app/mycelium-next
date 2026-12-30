use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures::stream::BoxStream;
use http::{HeaderName, HeaderValue};
use rmcp::{
    model::ClientJsonRpcMessage,
    transport::{
        auth::{AuthClient, AuthError, AuthorizationManager},
        streamable_http_client::{
            SseError, StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
            StreamableHttpResponseLimits,
        },
    },
};
use runtime_protocol::mcp::Secret;
use sse_stream::Sse;

use crate::login::{LoginStore, Refreshed};

type Failure = StreamableHttpError<reqwest::Error>;

/// The token for all groups, or an entered one, that went with the newest request.
#[derive(Clone, Default)]
pub struct SentToken(Arc<Mutex<Option<Secret>>>);

impl SentToken {
    pub fn new(token: Option<Secret>) -> Self {
        Self(Arc::new(Mutex::new(token)))
    }

    pub fn get(&self) -> Option<Secret> {
        self.held().clone()
    }

    fn set(&self, token: &Secret) {
        *self.held() = Some(token.clone());
    }

    fn held(&self) -> MutexGuard<'_, Option<Secret>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Sends requests to an MCP address with the login of a [`LoginStore`]. A sign-in that
/// [`LoginStore::refreshes`] is refreshed once for all requests that a server refuses
/// at the same time. `rmcp` alone would refresh it for each of them, and a server can
/// end the newest token when an older one of them arrives.
#[derive(Clone)]
pub struct LoginClient {
    rmcp: AuthClient<reqwest::Client>,
    store: LoginStore,
    sent: SentToken,
}

impl LoginClient {
    pub fn new(
        client: reqwest::Client,
        manager: AuthorizationManager,
        store: LoginStore,
        sent: SentToken,
    ) -> Self {
        Self {
            rmcp: AuthClient::new(client, manager),
            store,
            sent,
        }
    }

    /// Without a token, `call` leaves the login to `rmcp`.
    async fn send<T, F, Fut>(&self, token: Option<String>, call: F) -> Result<T, Failure>
    where
        F: Fn(Option<String>) -> Fut,
        Fut: Future<Output = Result<T, Failure>>,
    {
        if token.is_some() || !self.store.refreshes().await {
            return call(token).await;
        }

        let manager = self.rmcp.auth_manager.lock().await;
        let token = self.store.token_to_send(&manager).await;
        drop(manager);
        let Some(token) = token? else {
            return call(None).await;
        };
        self.sent.set(&token);
        let answered = call(Some(token.expose().to_owned())).await;
        let Err(StreamableHttpError::AuthRequired(challenge)) = answered else {
            return answered;
        };

        let manager = self.rmcp.auth_manager.lock().await;
        let refreshed = self.store.refresh_after(&token, &manager).await;
        drop(manager);
        match refreshed {
            Refreshed::Token(next) => {
                self.sent.set(&next);
                call(Some(next.expose().to_owned())).await
            }
            Refreshed::Ended => Err(StreamableHttpError::AuthRequired(challenge)),
            Refreshed::NotNow => {
                let reason = "the server did not give a new token".to_owned();
                Err(AuthError::TokenRefreshFailed(reason).into())
            }
        }
    }
}

impl StreamableHttpClient for LoginClient {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        let limits = StreamableHttpResponseLimits::default();
        self.post_message_with_response_limits(
            uri,
            message,
            session_id,
            auth_header,
            custom_headers,
            limits,
        )
        .await
    }

    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        self.send(auth_header, |token| {
            let (uri, message, session_id) = (uri.clone(), message.clone(), session_id.clone());
            let headers = custom_headers.clone();
            async move {
                match token {
                    Some(_) => {
                        let client = &self.rmcp.http_client;
                        client
                            .post_message_with_response_limits(
                                uri, message, session_id, token, headers, limits,
                            )
                            .await
                    }
                    None => {
                        self.rmcp
                            .post_message_with_response_limits(
                                uri, message, session_id, None, headers, limits,
                            )
                            .await
                    }
                }
            }
        })
        .await
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), Failure> {
        self.send(auth_header, |token| {
            let (uri, session_id) = (uri.clone(), session_id.clone());
            let headers = custom_headers.clone();
            async move {
                match token {
                    Some(_) => {
                        let client = &self.rmcp.http_client;
                        client.delete_session(uri, session_id, token, headers).await
                    }
                    None => {
                        self.rmcp
                            .delete_session(uri, session_id, None, headers)
                            .await
                    }
                }
            }
        })
        .await
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, Failure> {
        let limits = StreamableHttpResponseLimits::default();
        self.get_stream_with_max_sse_event_size(
            uri,
            session_id,
            last_event_id,
            auth_header,
            custom_headers,
            limits.max_sse_event_size,
        )
        .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, Failure> {
        self.send(auth_header, |token| {
            let (uri, session_id) = (uri.clone(), session_id.clone());
            let (last_event_id, headers) = (last_event_id.clone(), custom_headers.clone());
            async move {
                match token {
                    Some(_) => {
                        let client = &self.rmcp.http_client;
                        client
                            .get_stream_with_max_sse_event_size(
                                uri,
                                session_id,
                                last_event_id,
                                token,
                                headers,
                                max_sse_event_size,
                            )
                            .await
                    }
                    None => {
                        self.rmcp
                            .get_stream_with_max_sse_event_size(
                                uri,
                                session_id,
                                last_event_id,
                                None,
                                headers,
                                max_sse_event_size,
                            )
                            .await
                    }
                }
            }
        })
        .await
    }
}
