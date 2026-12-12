"""HyperInfer - High-performance Python SDK for LLM Gateway."""

from typing import TYPE_CHECKING, Any

from hyperinfer.client import Client
from hyperinfer.config import Config, Quota, RoutingRule

# This block is seen by IDEs/Linters but ignored at runtime
if TYPE_CHECKING:
    from hyperinfer._hyperinfer import (
        HyperInferClient,
        ProviderRegistryWrapper,
        create_provider_registry,
    )

__version__ = "0.3.0"
__all__ = [
    "HyperInferClient",
    "Client",
    "Config",
    "Quota",
    "RoutingRule",
    "ProviderRegistryWrapper",
    "create_provider_registry",
]


def __getattr__(name: str) -> Any:
    """Lazy-load native Rust extension objects."""
    if name in ("HyperInferClient", "ProviderRegistryWrapper", "create_provider_registry"):
        try:
            from hyperinfer import _hyperinfer
        except ModuleNotFoundError:
            raise ImportError(
                f"{name} requires the native Rust extension. "
                "Ensure hyperinfer is installed with binary dependencies."
            ) from None
        return getattr(_hyperinfer, name)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
