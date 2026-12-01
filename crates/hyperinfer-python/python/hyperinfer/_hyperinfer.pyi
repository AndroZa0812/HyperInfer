"""
Type stubs for the ``_hyperinfer`` native extension module.

These stubs allow IDEs (PyCharm, VS Code) and static type-checkers
(mypy, pyright) to understand the Rust-exported symbols without requiring
the compiled ``.so`` / ``.pyd`` binary at analysis time.
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

def init_langfuse_telemetry(
    public_key: str,
    secret_key: str,
    langfuse_host: str | None = None,
) -> None:
    """Initialize OpenTelemetry pointing at a Langfuse instance.

    Langfuse's OTLP endpoint requires HTTP Basic Authentication.

    Args:
        public_key: The Langfuse public key (acts as username).
        secret_key: The Langfuse secret key (acts as password).
        langfuse_host: Optional host URL. Defaults to 'https://cloud.langfuse.com'.

    Raises:
        RuntimeError: If telemetry fails to initialize.
    """
    ...

def init_telemetry(endpoint: str) -> None:
    """Initialize OpenTelemetry with a generic OTLP endpoint.

    Args:
        endpoint: The OTLP HTTP endpoint URL (e.g. ``http://localhost:4318/v1/traces``).

    Raises:
        RuntimeError: If telemetry fails to initialize.
    """
    ...

def init_telemetry_with_headers(
    endpoint: str,
    headers: dict[str, str] | list[tuple[str, str]],
) -> None:
    """Initialize OpenTelemetry with a generic OTLP endpoint and custom headers.

    Args:
        endpoint: The OTLP HTTP endpoint URL.
        headers: Custom HTTP headers as a dict or list of (name, value) tuples.

    Raises:
        RuntimeError: If telemetry fails to initialize.
    """
    ...

def shutdown_telemetry() -> None:
    """Flush and shut down the global tracer provider.

    Should be called before process exit to ensure all buffered spans are exported.
    """
    ...

def record_span(name: str) -> None:
    """Emit a completed span through the configured tracing/OpenTelemetry pipeline.

    Args:
        name: The name of the span to record.
    """
    ...

class HyperInferClient:
    """Low-level PyO3-exported Rust client.

    Prefer using the high-level :class:`hyperinfer.Client` wrapper which
    wraps this class and wires the :class:`hyperinfer.Config` builder.

    Args:
        redis_url: Redis connection URL used for rate-limiting and async
            telemetry (e.g. ``"redis://localhost:6379"``).
        config: Optional configuration dictionary as produced by
            :meth:`hyperinfer.Config.to_dict`.  When omitted an empty
            configuration is used.
    """

    def __init__(
        self,
        redis_url: str,
        config: dict[str, Any] | None = None,
    ) -> None: ...
    async def init(self) -> None:
        """Initialise the underlying Rust client.

        Must be awaited before calling :meth:`chat`.  Idempotent - subsequent
        calls are no-ops.
        """
        ...

    async def chat(
        self,
        key: str,
        request: dict[str, Any],
    ) -> dict[str, Any]:
        """Send a chat request through the data plane.

        Args:
            key: Virtual key used for rate-limiting and telemetry attribution.
            request: Request dict with the following structure::

                {
                    "model": "gpt-4",
                    "messages": [
                        {"role": "user", "content": "Hello"},
                    ],
                    "temperature": 0.7,   # optional
                    "max_tokens": 1024,   # optional
                }

        Returns:
            Response dict::

                {
                    "id": "chatcmpl-...",
                    "model": "gpt-4",
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": "..."},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {
                        "input_tokens": 12,
                        "output_tokens": 34,
                    },
                }

        Raises:
            RuntimeError: If the client has not been initialised via
                :meth:`init`, if the rate limit is exceeded, or if the
                upstream provider returns an error.
        """
        ...

    async def chat_stream(
        self,
        key: str,
        request: dict[str, Any],
    ) -> AsyncIterator[dict[str, Any]]:
        """Stream token chunks through the data plane.

        Returns an async iterator that yields one chunk dict per SSE event::

            {
                "id": "chatcmpl-...",
                "model": "gpt-4",
                "delta": "Hello",        # incremental text
                "finish_reason": None,   # "stop" on the last chunk
                "usage": None,           # dict with token counts on last chunk
            }

        Args:
            key: Virtual key used for rate-limiting and telemetry attribution.
            request: Same shape as :meth:`chat`.

        Raises:
            RuntimeError: If the client has not been initialised.
        """
        ...

    async def set_mirror(self, model: str | None = None, sample_rate: float | None = None) -> None:
        """Configure traffic mirroring for the client.

        Args:
            model: Target model for the shadow request.
            sample_rate: Fraction of requests to mirror in [0.0, 1.0].
        """
        ...

    async def close(self) -> None:
        """Flush pending telemetry and release resources.

        Optional - safe to call multiple times.
        """
        ...

    async def init_with_registry(self, registry_wrapper: ProviderRegistryWrapper) -> None:
        """Initialize the client with a shared provider registry.

        Args:
            registry_wrapper: A ProviderRegistryWrapper instance containing
                Python-registered providers.
        """
        ...

class ProviderRegistryWrapper:
    """Wrapper around the Rust provider registry for Python interop.

    Allows Python code to register custom provider callables that can be
    used by the HyperInferClient for LLM calls.
    """

    def __init__(self) -> None: ...
    def register_provider(
        self,
        name: str,
        chat_callable: Any,
        stream_callable: Any | None = None,
    ) -> None:
        """Register a custom provider.

        Args:
            name: Provider name (e.g., "my-custom-provider").
            chat_callable: Async callable for chat requests.
            stream_callable: Optional async callable for streaming requests.
        """
        ...

    def unregister_provider(self, name: str) -> bool:
        """Unregister a provider by name.

        Args:
            name: Provider name to unregister.

        Returns:
            True if the provider was found and removed, False otherwise.
        """
        ...

    def list_providers(self) -> list[str]:
        """List all registered provider names."""
        ...

    def contains(self, name: str) -> bool:
        """Check if a provider is registered.

        Args:
            name: Provider name to check.

        Returns:
            True if the provider is registered, False otherwise.
        """
        ...

def create_provider_registry() -> ProviderRegistryWrapper:
    """Create a new provider registry wrapper.

    Returns:
        A new ProviderRegistryWrapper instance.
    """
    ...

class ChunkStream:
    """Async iterator over SSE token chunks.  Returned by :meth:`HyperInferClient.chat_stream`."""

    def __aiter__(self) -> ChunkStream: ...
    async def __anext__(self) -> dict[str, Any]: ...
