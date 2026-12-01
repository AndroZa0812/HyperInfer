def init_langfuse_telemetry(
    public_key: str, secret_key: str, langfuse_host: str | None = None
) -> None:
    """Initialize OpenTelemetry pointing at a Langfuse instance."""
    from hyperinfer._hyperinfer import init_langfuse_telemetry as _init

    _init(public_key, secret_key, langfuse_host)


def init_telemetry(endpoint: str) -> None:
    """Initialize OpenTelemetry with a generic OTLP endpoint.

    Args:
        endpoint: The OTLP HTTP endpoint URL (e.g. ``http://localhost:4318/v1/traces``).
    """
    from hyperinfer._hyperinfer import init_telemetry as _init

    _init(endpoint)


def init_telemetry_with_headers(
    endpoint: str, headers: dict[str, str] | list[tuple[str, str]]
) -> None:
    """Initialize OpenTelemetry with a generic OTLP endpoint and custom headers.

    Args:
        endpoint: The OTLP HTTP endpoint URL.
        headers: Custom HTTP headers as a dict or list of (name, value) tuples.
    """
    from hyperinfer._hyperinfer import init_telemetry_with_headers as _init

    _init(endpoint, headers)


def shutdown_telemetry() -> None:
    """Flush and shut down the global tracer provider."""
    from hyperinfer._hyperinfer import shutdown_telemetry as _shutdown

    _shutdown()


def record_span(name: str) -> None:
    """Emit a completed span through the configured tracing/OpenTelemetry pipeline."""
    from hyperinfer._hyperinfer import record_span as _record

    _record(name)
