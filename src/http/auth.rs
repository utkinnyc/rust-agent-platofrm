//! Bearer-token middleware: puts the caller's `AuthDevice` into the request.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum_extra::TypedHeader;
use axum_extra::headers::Authorization;
use axum_extra::headers::authorization::Bearer;
use axum_extra::typed_header::TypedHeaderRejection;

use crate::Error;
use crate::auth::Auth;

pub async fn require_device(
    State(auth): State<Arc<Auth>>,
    bearer: Result<TypedHeader<Authorization<Bearer>>, TypedHeaderRejection>,
    mut req: Request,
    next: Next,
) -> Response {
    let Ok(TypedHeader(Authorization(bearer))) = bearer else {
        return Error::Unauthorized.into_response();
    };
    match auth.authenticate(bearer.token()).await {
        Ok(Some(who)) => {
            let span = tracing::Span::current();
            span.record("user_id", tracing::field::display(who.user_id));
            span.record("device_id", tracing::field::display(who.device_id));
            req.extensions_mut().insert(who);
            next.run(req).await
        }
        Ok(None) => Error::Unauthorized.into_response(),
        Err(e) => e.into_response(),
    }
}
