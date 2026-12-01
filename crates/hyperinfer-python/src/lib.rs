//! Python bindings for HyperInfer Client Library
//!
//! This crate provides PyO3 bindings to expose the Rust Data Plane functionality
//! to Python environments.

mod client;
mod providers;
mod registry_wrapper;
mod types;

pub use client::{ChunkStream, HyperInferClient};
pub use registry_wrapper::{create_provider_registry, ProviderRegistryWrapper};

use pyo3::prelude::*;

/// Python-compatible OTLP headers: accepts either a dict or a list of tuples.
enum OtlpHeaders {
    Dict(std::collections::HashMap<String, String>),
    List(Vec<(String, String)>),
}

impl<'a, 'py> FromPyObject<'a, 'py> for OtlpHeaders {
    type Error = PyErr;

    fn extract(obj: pyo3::Borrowed<'a, 'py, PyAny>) -> Result<Self, Self::Error> {
        // Try dict first
        if let Ok(map) = obj.extract::<std::collections::HashMap<String, String>>() {
            return Ok(OtlpHeaders::Dict(map));
        }
        // Try list of tuples
        if let Ok(pairs) = obj.extract::<Vec<(String, String)>>() {
            return Ok(OtlpHeaders::List(pairs));
        }
        Err(pyo3::exceptions::PyTypeError::new_err(
            "headers must be a dict[str, str] or list[tuple[str, str]]",
        ))
    }
}

impl OtlpHeaders {
    fn into_vec(self) -> Vec<(String, String)> {
        match self {
            OtlpHeaders::Dict(map) => map.into_iter().collect(),
            OtlpHeaders::List(pairs) => pairs,
        }
    }
}

#[pyfunction]
#[pyo3(signature = (public_key, secret_key, langfuse_host=None))]
fn init_langfuse_telemetry(
    public_key: &str,
    secret_key: &str,
    langfuse_host: Option<&str>,
) -> PyResult<()> {
    hyperinfer_client::init_langfuse_telemetry(public_key, secret_key, langfuse_host)
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn shutdown_telemetry(py: Python<'_>) {
    py.detach(hyperinfer_client::shutdown_telemetry);
}

#[pyfunction]
fn record_span(name: &str) {
    hyperinfer_client::record_span(name);
}

#[pyfunction]
fn init_telemetry(endpoint: &str) -> PyResult<()> {
    hyperinfer_client::init_telemetry(endpoint)
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
}

#[pyfunction]
fn init_telemetry_with_headers(endpoint: &str, headers: OtlpHeaders) -> PyResult<()> {
    let headers_vec = headers.into_vec();
    hyperinfer_client::init_telemetry_with_headers(endpoint, headers_vec)
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
}

#[pymodule]
fn _hyperinfer(_py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<HyperInferClient>()?;
    m.add_class::<ChunkStream>()?;
    m.add_class::<ProviderRegistryWrapper>()?;
    m.add_function(wrap_pyfunction!(init_langfuse_telemetry, m)?)?;
    m.add_function(wrap_pyfunction!(shutdown_telemetry, m)?)?;
    m.add_function(wrap_pyfunction!(record_span, m)?)?;
    m.add_function(wrap_pyfunction!(init_telemetry, m)?)?;
    m.add_function(wrap_pyfunction!(init_telemetry_with_headers, m)?)?;
    m.add_function(wrap_pyfunction!(create_provider_registry, m)?)?;
    Ok(())
}
