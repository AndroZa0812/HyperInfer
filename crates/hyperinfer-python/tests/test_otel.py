"""Tests for OpenTelemetry / Langfuse integration.

These tests verify:
1. The Python-level OTel initialisation helpers exposed by the ``hyperinfer``
   package produce correctly-formatted Langfuse OTLP endpoints and
   Authorization headers.
2. The ``Config`` builder produces a dict that can be consumed by the
   OTel helpers without errors.
3. Generic OTLP init functions (init_telemetry, init_telemetry_with_headers)
   work with dict and list-of-tuples header formats.

All tests run without a live OTLP endpoint – they use a mock HTTP server to
capture export requests so no real Redis or Langfuse instance is required.
"""

from __future__ import annotations

import base64
import http.server
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler
from typing import Any

from hyperinfer.telemetry import init_langfuse_telemetry, record_span, shutdown_telemetry

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _make_basic_auth(public_key: str, secret_key: str) -> str:
    """Reproduce the Base64 Basic-Auth encoding used by the Rust client."""
    token = base64.b64encode(f"{public_key}:{secret_key}".encode()).decode()
    return f"Basic {token}"


# ---------------------------------------------------------------------------
# Unit tests – Langfuse Basic-Auth header encoding
# ---------------------------------------------------------------------------


class TestLangfuseAuthEncoding:
    """Verify the Authorization header format expected by Langfuse."""

    def test_basic_auth_format(self):
        header = _make_basic_auth("pk-lf-test", "sk-lf-test")
        assert header.startswith("Basic ")

    def test_basic_auth_round_trip(self):
        public_key = "pk-lf-abc123"
        secret_key = "sk-lf-xyz789"
        header = _make_basic_auth(public_key, secret_key)
        encoded = header.removeprefix("Basic ")
        decoded = base64.b64decode(encoded).decode()
        assert decoded == f"{public_key}:{secret_key}"

    def test_basic_auth_special_characters(self):
        """Keys containing special chars must still encode correctly."""
        public_key = "pk-lf-test+/="
        secret_key = "sk-lf-test+/="
        header = _make_basic_auth(public_key, secret_key)
        encoded = header.removeprefix("Basic ")
        decoded = base64.b64decode(encoded).decode()
        assert decoded == f"{public_key}:{secret_key}"

    def test_langfuse_endpoint_construction(self):
        host = "https://cloud.langfuse.com"
        expected = f"{host}/api/public/otel/v1/traces"
        # Mirror the Rust logic
        endpoint = f"{host}/api/public/otel/v1/traces"
        assert endpoint == expected

    def test_langfuse_custom_host_endpoint(self):
        host = "https://langfuse.example.com"
        endpoint = f"{host}/api/public/otel/v1/traces"
        assert endpoint == "https://langfuse.example.com/api/public/otel/v1/traces"

    def test_langfuse_trailing_slash_normalization(self):
        """Host URLs with trailing slashes should normalize correctly."""
        host = "https://cloud.langfuse.com/"
        # Rust normalizes trailing slashes before appending the path
        endpoint = f"{host.rstrip('/')}/api/public/otel/v1/traces"
        assert endpoint == "https://cloud.langfuse.com/api/public/otel/v1/traces"


# ---------------------------------------------------------------------------
# Mock OTLP collector – verifies span export reaches the configured endpoint
# ---------------------------------------------------------------------------


class _OtlpRequestCapture:
    """Thread-safe accumulator for captured OTLP HTTP requests."""

    def __init__(self):
        self.requests: list[dict[str, Any]] = []
        self._lock = threading.Lock()

    def record(self, path: str, headers: dict[str, str], body: bytes) -> None:
        with self._lock:
            self.requests.append({"path": path, "headers": headers, "body": body})

    @property
    def count(self) -> int:
        with self._lock:
            return len(self.requests)


_capture = _OtlpRequestCapture()


class _Handler(BaseHTTPRequestHandler):
    def do_POST(self):  # noqa: N802
        content_length = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(content_length)
        _capture.record(
            self.path,
            {k.lower(): v for k, v in self.headers.items()},
            body,
        )
        self.send_response(200)
        self.end_headers()

    def log_message(self, format, *args):  # noqa: A002
        # Suppress server log noise during tests.
        pass


class TestMockOtlpCollector:
    """Spin up a local HTTP server and verify the Langfuse auth header is sent."""

    def test_authorization_header_contains_basic_auth(self):
        """Perform a real OTLP export and verify the captured request."""
        public_key = "pk-lf-mock"
        secret_key = "sk-lf-mock"

        # Start a local HTTP server
        server = http.server.HTTPServer(("localhost", 0), _Handler)
        port = server.server_address[1]
        host = f"http://localhost:{port}"

        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        try:
            # Clear any previously captured requests
            with _capture._lock:
                _capture.requests.clear()

            # Initialize telemetry to point to the mock server (with trailing slash)
            init_langfuse_telemetry(public_key, secret_key, langfuse_host=f"{host}/")

            # Emit a span through the Rust telemetry pipeline
            record_span("test-auth-span")

            # Force flush the batch processor
            shutdown_telemetry()

            # Verify the captured request
            assert _capture.count > 0, "Expected at least one OTLP export request"
            req = _capture.requests[-1]
            assert req["path"] == "/api/public/otel/v1/traces"
            assert req["headers"].get("x-langfuse-ingestion-version") == "4"
            auth_header = req["headers"].get("authorization", "")
            expected = _make_basic_auth(public_key, secret_key)
            assert auth_header == expected, f"Expected {expected}, got {auth_header}"
            assert b"test-auth-span" in req["body"]

        finally:
            server.shutdown()
            server_thread.join()


# ---------------------------------------------------------------------------
# Generic OTLP init tests (run in subprocesses due to OnceLock)
# ---------------------------------------------------------------------------


def _run_subprocess_test(endpoint: str, headers: Any, span_name: str) -> None:
    """Run an OTLP init test in a fresh subprocess."""
    headers_code = repr(headers)

    code = f"""
from hyperinfer.telemetry import init_telemetry, init_telemetry_with_headers, record_span, shutdown_telemetry

endpoint = {endpoint!r}
headers = {headers_code}
span_name = {span_name!r}

if headers is None:
    init_telemetry(endpoint)
else:
    init_telemetry_with_headers(endpoint, headers)

record_span(span_name)
shutdown_telemetry()
"""
    result = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        timeout=30,
    )
    if result.returncode != 0:
        raise RuntimeError(f"Subprocess failed: {result.stderr}")


class TestGenericOtlpInit:
    """Test init_telemetry and init_telemetry_with_headers with mock collector."""

    def test_init_telemetry_basic(self):
        """Test basic init_telemetry with a mock OTLP collector."""
        server = http.server.HTTPServer(("127.0.0.1", 0), _Handler)
        port = server.server_address[1]
        endpoint = f"http://127.0.0.1:{port}/v1/traces"

        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        try:
            with _capture._lock:
                _capture.requests.clear()

            _run_subprocess_test(endpoint, None, "test-basic-span")

            assert _capture.count > 0, "Expected at least one OTLP export request"
            req = _capture.requests[-1]
            assert req["path"] == "/v1/traces"
            assert b"test-basic-span" in req["body"]

        finally:
            server.shutdown()
            server_thread.join()

    def test_init_telemetry_with_headers_dict(self):
        """Test init_telemetry_with_headers with dict headers (LangSmith-style)."""
        server = http.server.HTTPServer(("127.0.0.1", 0), _Handler)
        port = server.server_address[1]
        endpoint = f"http://127.0.0.1:{port}/otel/v1/traces"
        headers = {"x-api-key": "ls-test-key", "Langsmith-Project": "hyperinfer-demo"}

        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        try:
            with _capture._lock:
                _capture.requests.clear()

            _run_subprocess_test(endpoint, headers, "test-dict-headers")

            assert _capture.count > 0, "Expected at least one OTLP export request"
            req = _capture.requests[-1]
            assert req["path"] == "/otel/v1/traces"
            assert req["headers"].get("x-api-key") == "ls-test-key"
            assert req["headers"].get("langsmith-project") == "hyperinfer-demo"
            assert b"test-dict-headers" in req["body"]

        finally:
            server.shutdown()
            server_thread.join()

    def test_init_telemetry_with_headers_list(self):
        """Test init_telemetry_with_headers with list-of-tuples headers."""
        server = http.server.HTTPServer(("127.0.0.1", 0), _Handler)
        port = server.server_address[1]
        endpoint = f"http://127.0.0.1:{port}/otel/v1/traces"
        headers = [("x-api-key", "ls-tuple-key"), ("x-custom", "val")]

        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        try:
            with _capture._lock:
                _capture.requests.clear()

            _run_subprocess_test(endpoint, headers, "test-list-headers")

            assert _capture.count > 0, "Expected at least one OTLP export request"
            req = _capture.requests[-1]
            assert req["path"] == "/otel/v1/traces"
            assert req["headers"].get("x-api-key") == "ls-tuple-key"
            assert req["headers"].get("x-custom") == "val"
            assert b"test-list-headers" in req["body"]

        finally:
            server.shutdown()
            server_thread.join()

    def test_init_telemetry_with_headers_invalid_type(self):
        """Test that invalid header types raise TypeError."""
        import pytest
        from hyperinfer.telemetry import init_telemetry_with_headers

        # Non-collection type
        with pytest.raises(TypeError):
            init_telemetry_with_headers("http://localhost:4318/v1/traces", 123)

        # Dict with non-string values
        with pytest.raises(TypeError):
            init_telemetry_with_headers("http://localhost:4318/v1/traces", {"x-api-key": 123})


# ---------------------------------------------------------------------------
# Config → OTel integration
# ---------------------------------------------------------------------------


class TestConfigOtelIntegration:
    """Verify Config.to_dict() produces values usable by OTel configuration."""

    def test_config_dict_has_expected_keys(self):
        from hyperinfer.config import Config

        cfg = (
            Config()
            .with_api_key("openai", "sk-test")
            .with_alias("my-model", "openai/gpt-4")
            .with_quota("my-key", rpm=60, tpm=10000)
            .with_default_provider("openai")
        )
        d = cfg.to_dict()

        assert "api_keys" in d
        assert "routing_rules" in d
        assert "quotas" in d
        assert "model_aliases" in d
        assert "default_provider" in d

    def test_config_api_keys_accessible(self):
        from hyperinfer.config import Config

        cfg = Config().with_api_key("openai", "sk-test-123")
        d = cfg.to_dict()
        assert d["api_keys"]["openai"] == "sk-test-123"

    def test_config_model_aliases_accessible(self):
        from hyperinfer.config import Config

        cfg = Config().with_alias("fast-gpt", "openai/gpt-3.5-turbo")
        d = cfg.to_dict()
        assert d["model_aliases"]["fast-gpt"] == "openai/gpt-3.5-turbo"

    def test_config_quota_fields(self):
        from hyperinfer.config import Config

        cfg = Config().with_quota("key1", rpm=100, tpm=5000, budget_cents=500)
        d = cfg.to_dict()
        quota = d["quotas"]["key1"]
        assert quota["max_requests_per_minute"] == 100
        assert quota["max_tokens_per_minute"] == 5000
        assert quota["budget_cents"] == 500

    def test_config_default_provider(self):
        from hyperinfer.config import Config

        cfg = Config().with_default_provider("anthropic")
        d = cfg.to_dict()
        assert d["default_provider"] == "anthropic"

    def test_config_routing_rule(self):
        from hyperinfer.config import Config

        cfg = Config().with_routing_rule("primary", priority=1, fallbacks=["gpt-4", "claude-3"])
        d = cfg.to_dict()
        assert len(d["routing_rules"]) == 1
        rule = d["routing_rules"][0]
        assert rule["name"] == "primary"
        assert rule["priority"] == 1
        assert rule["fallback_models"] == ["gpt-4", "claude-3"]
