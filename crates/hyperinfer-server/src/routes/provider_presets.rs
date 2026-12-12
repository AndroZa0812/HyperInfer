//! Server-driven provider presets for discovery, defaults, and UI hints.
//!
//! Thin wrapper over the shared `hyperinfer-core` catalog (PR 1 of the
//! provider-based design): the preset table itself lives in core so
//! HyperCode and the server render one list. This module keeps the
//! historical server-side import paths (`ProviderPreset`,
//! `TokenizerCapability`, `builtin_provider_presets`,
//! `find_provider_preset`) working for existing consumers.

use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;

use crate::auth::RequireAdmin;

pub use hyperinfer_core::{
    builtin_provider_presets, find_provider_preset, PresetKind, ProviderPreset, TokenizerCapability,
};

#[derive(Serialize)]
pub struct ProviderPresetsResponse {
    providers: Vec<ProviderPreset>,
    allow_localhost_upstreams: bool,
}

pub async fn list_provider_presets(
    _admin: RequireAdmin,
) -> Result<Json<ProviderPresetsResponse>, (StatusCode, String)> {
    Ok(Json(ProviderPresetsResponse {
        providers: builtin_provider_presets(),
        allow_localhost_upstreams: crate::proxy::allow_localhost_upstreams(),
    }))
}
