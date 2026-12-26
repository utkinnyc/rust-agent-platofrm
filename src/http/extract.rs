//! axum's extractors, but rejections answer in the contract's error JSON.

use axum::extract::rejection::{BytesRejection, JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::Error;

#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(Error))]
pub struct Json<T>(pub T);

#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(Error))]
pub struct Path<T>(pub T);

#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Query), rejection(Error))]
pub struct Query<T>(pub T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

macro_rules! rejections {
    ($($r:ty),+) => {$(
        impl From<$r> for Error {
            fn from(r: $r) -> Self {
                let message = r.body_text();
                match r.status() {
                    StatusCode::PAYLOAD_TOO_LARGE => Error::TooLarge(message),
                    StatusCode::UNPROCESSABLE_ENTITY => Error::Invalid(message),
                    _ => Error::BadRequest(message),
                }
            }
        }
    )+};
}
rejections!(JsonRejection, PathRejection, QueryRejection, BytesRejection);
