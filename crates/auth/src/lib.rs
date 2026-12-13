//! Authentication domain for OpenProxy (ported from 9Router).
//!
//! Modules by concern, not by former micro-crate:
//! - [`constants`] — OAuth client metadata / AWS region.
//! - [`oauth`] — providers, services, utils (PKCE/UI), provider helpers, credential manager.
//! - [`oidc`] — OIDC config/URL/claims + callback cookies.
//! - [`saml`] — SAML config/claims/X.509 + start-route helpers.
//! - [`session`] — auth-status/require-login/logout/reset-password shaping, web-login rows, MiMo session codec.
//! - [`token_refresh`] — refresh classification, lead times, credential formatting.
//! - [`web_login`] — web-login provider catalog.
//! - [`browser_capture`] — CDP headed/headless web-login capture.
//! - [`web_identity`] — web-cookie identity/liveness probes.
//! - [`oidc_jwt`] — OIDC ID-token JWS verification (RS/PS/ES/HS).
//!
//! Network/DB/CSPRNG/secret-store IO from the JS originals stays JS-side;
//! pure shaping/parsing/classification logic is ported here.

pub mod browser_capture;
pub mod constants;
pub(crate) mod date_parse;
pub(crate) mod des3;
pub mod oauth;
pub mod oidc;
pub mod oidc_jwt;
pub mod password;
pub mod rsa_keys;
pub mod saml;
pub mod saml_dsig;
pub mod session;
pub mod token_refresh;
pub mod web_identity;
pub mod web_login;
