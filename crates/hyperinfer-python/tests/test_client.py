"""Tests for Client class."""

import asyncio
import os
from unittest import mock

import pytest
from hyperinfer import Client
from hyperinfer.config import Config


class TestClientInit:
    """Test Client initialization."""

    def test_init_defaults(self):
        """Test Client initialization with defaults."""
        with mock.patch.dict(os.environ, {}, clear=True):
            client = Client()
        assert client._redis_url == "redis://localhost:6379"
        assert client._virtual_key == "default"
        assert client._config_dict is None

    def test_init_with_redis_url(self):
        """Test Client initialization with custom redis URL."""
        client = Client(redis_url="redis://custom:6379")
        assert client._redis_url == "redis://custom:6379"

    def test_init_with_virtual_key(self):
        """Test Client initialization with custom virtual key."""
        client = Client(virtual_key="my-key")
        assert client._virtual_key == "my-key"

    def test_init_with_config(self):
        """Test Client initialization with Config object."""
        config = Config().with_api_key("openai", "sk-test")
        client = Client(config=config)
        assert client._config_dict["api_keys"] == {"openai": "sk-test"}

    def test_init_with_api_keys_kwarg(self):
        """Test Client initialization with api_keys kwarg."""
        client = Client(api_keys={"openai": "sk-test"})
        assert client._config_dict["api_keys"] == {"openai": "sk-test"}

    def test_init_with_model_aliases_kwarg(self):
        """Test Client initialization with model_aliases kwarg."""
        client = Client(model_aliases={"fast": "gpt-4o-mini"})
        assert client._config_dict["model_aliases"] == {"fast": "gpt-4o-mini"}

    def test_init_with_routing_rules_kwarg(self):
        """Test Client initialization with routing_rules kwarg."""
        rules = [{"name": "primary", "priority": 10, "fallback_models": ["gpt-4"]}]
        client = Client(routing_rules=rules)
        assert client._config_dict["routing_rules"] == rules

    def test_init_with_quotas_kwarg(self):
        """Test Client initialization with quotas kwarg."""
        client = Client(quotas={"default": {"rpm": 60}})
        assert client._config_dict["quotas"]["default"]["max_requests_per_minute"] == 60

    def test_init_with_default_provider_kwarg(self):
        """Test Client initialization with default_provider kwarg."""
        client = Client(default_provider="openai")
        assert client._config_dict["default_provider"] == "openai"

    def test_init_config_with_overrides(self):
        """Test Client initialization with config and keyword overrides."""
        config = Config().with_api_key("openai", "sk-original")
        client = Client(config=config, api_keys={"anthropic": "sk-ant"})
        assert client._config_dict["api_keys"]["openai"] == "sk-original"
        assert client._config_dict["api_keys"]["anthropic"] == "sk-ant"

    def test_init_from_env(self):
        """Test Client initialization reads from environment."""
        with mock.patch.dict(
            os.environ,
            {"OPENAI_API_KEY": "sk-env", "HYPERINFER_DEFAULT_PROVIDER": "openai"},
            clear=True,
        ):
            client = Client()
        assert client._config_dict["api_keys"] == {"openai": "sk-env"}
        assert client._config_dict["default_provider"] == "openai"

    def test_init_from_env_no_vars(self):
        """Test Client initialization with no env vars results in None config."""
        with mock.patch.dict(os.environ, {}, clear=True):
            client = Client()
        assert client._config_dict is None


class TestClientChat:
    """Test Client.chat() method."""

    def test_chat_legacy_style(self):
        """Test chat with legacy 3-arg style."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat = mock.AsyncMock(return_value={"choices": []})
        client._initialized = True

        import asyncio

        asyncio.run(
            client.chat(
                key="my-key",
                model="gpt-4",
                messages=[{"role": "user", "content": "Hello"}],
            )
        )

        client._inner.chat.assert_called_once_with(
            "my-key",
            {"model": "gpt-4", "messages": [{"role": "user", "content": "Hello"}]},
        )

    def test_chat_pythonic_style(self):
        """Test chat with Pythonic keyword style."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat = mock.AsyncMock(return_value={"choices": []})
        client._initialized = True

        import asyncio

        asyncio.run(
            client.chat(
                model="gpt-4",
                messages=[{"role": "user", "content": "Hello"}],
            )
        )

        client._inner.chat.assert_called_once_with(
            "default",
            {"model": "gpt-4", "messages": [{"role": "user", "content": "Hello"}]},
        )

    def test_chat_shorthand_style(self):
        """Test chat with shorthand 2-arg style."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat = mock.AsyncMock(return_value={"choices": []})
        client._initialized = True

        import asyncio

        asyncio.run(client.chat("gpt-4", [{"role": "user", "content": "Hello"}]))

        client._inner.chat.assert_called_once_with(
            "default",
            {"model": "gpt-4", "messages": [{"role": "user", "content": "Hello"}]},
        )

    def test_chat_with_tools(self):
        """Test chat with tools parameter."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat = mock.AsyncMock(return_value={"choices": []})
        client._initialized = True

        import asyncio

        tools = [{"type": "function", "function": {"name": "test"}}]
        asyncio.run(
            client.chat(
                model="gpt-4",
                messages=[{"role": "user", "content": "Hello"}],
                tools=tools,
            )
        )

        call_args = client._inner.chat.call_args
        assert call_args[0][1]["tools"] == tools

    def test_chat_with_tool_choice(self):
        """Test chat with tool_choice parameter."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat = mock.AsyncMock(return_value={"choices": []})
        client._initialized = True

        import asyncio

        asyncio.run(
            client.chat(
                model="gpt-4",
                messages=[{"role": "user", "content": "Hello"}],
                tool_choice="auto",
            )
        )

        call_args = client._inner.chat.call_args
        assert call_args[0][1]["tool_choice"] == "auto"

    def test_chat_with_response_format(self):
        """Test chat with response_format parameter."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat = mock.AsyncMock(return_value={"choices": []})
        client._initialized = True

        import asyncio

        response_format = {"type": "json_object"}
        asyncio.run(
            client.chat(
                model="gpt-4",
                messages=[{"role": "user", "content": "Hello"}],
                response_format=response_format,
            )
        )

        call_args = client._inner.chat.call_args
        assert call_args[0][1]["response_format"] == response_format

    def test_chat_requires_model_and_messages(self):
        """Test chat raises ValueError when model or messages are omitted."""
        import asyncio

        import pytest

        client = Client()
        with pytest.raises(ValueError, match="model"):
            asyncio.run(client.chat(messages=[{"role": "user", "content": "Hello"}]))
        with pytest.raises(ValueError, match="messages"):
            asyncio.run(client.chat(model="gpt-4"))


class TestClientStream:
    """Test Client.stream() method."""

    @staticmethod
    async def _empty_aiter():
        if False:
            yield {}

    def test_stream_pythonic_style(self):
        """Test stream with Pythonic keyword style."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat_stream = mock.AsyncMock(return_value=self._empty_aiter())
        client._initialized = True

        import asyncio

        async def collect():
            return [
                chunk
                async for chunk in client.stream(
                    model="gpt-4",
                    messages=[{"role": "user", "content": "Hello"}],
                )
            ]

        asyncio.run(collect())

        client._inner.chat_stream.assert_called_once_with(
            "default",
            {"model": "gpt-4", "messages": [{"role": "user", "content": "Hello"}]},
        )

    def test_stream_shorthand_style(self):
        """Test stream with shorthand 2-arg style."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat_stream = mock.AsyncMock(return_value=self._empty_aiter())
        client._initialized = True

        import asyncio

        async def collect():
            return [
                chunk
                async for chunk in client.stream(
                    "gpt-4",
                    [{"role": "user", "content": "Hello"}],
                )
            ]

        asyncio.run(collect())

        client._inner.chat_stream.assert_called_once_with(
            "default",
            {"model": "gpt-4", "messages": [{"role": "user", "content": "Hello"}]},
        )

    def test_stream_with_tools(self):
        """Test stream with tools parameter."""
        client = Client()
        client._inner = mock.MagicMock()
        client._inner.chat_stream = mock.AsyncMock(return_value=self._empty_aiter())
        client._initialized = True

        import asyncio

        tools = [{"type": "function", "function": {"name": "test"}}]

        async def collect():
            return [
                chunk
                async for chunk in client.stream(
                    model="gpt-4",
                    messages=[{"role": "user", "content": "Hello"}],
                    tools=tools,
                )
            ]

        asyncio.run(collect())

        call_args = client._inner.chat_stream.call_args
        assert call_args[0][1]["tools"] == tools


class TestProviderRegistry:
    """Test provider_registry parameter on Client."""

    def test_client_stores_provider_registry(self):
        """Client should store the provider_registry parameter."""
        registry = object()  # Mock registry
        client = Client(provider_registry=registry)
        assert client._provider_registry is registry

    def test_client_default_no_provider_registry(self):
        """Client without provider_registry should have None."""
        client = Client()
        assert client._provider_registry is None

    def test_init_with_provider_registry(self):
        """Client.init() should call init_with_registry when provider_registry is set."""
        mock_client = mock.MagicMock()
        mock_client.init = mock.AsyncMock()
        mock_client.init_with_registry = mock.AsyncMock()

        registry = object()
        client = Client(provider_registry=registry)
        client._inner = mock_client

        asyncio.run(client.init())

        mock_client.init_with_registry.assert_called_once_with(registry)
        mock_client.init.assert_not_called()

    def test_init_without_provider_registry(self):
        """Client.init() should call init() when no provider_registry is set."""
        mock_client = mock.MagicMock()
        mock_client.init = mock.AsyncMock()
        mock_client.init_with_registry = mock.AsyncMock()

        client = Client()
        client._inner = mock_client

        asyncio.run(client.init())

        mock_client.init.assert_called_once()
        mock_client.init_with_registry.assert_not_called()


class TestClientClose:
    """Test Client.close() method."""

    def test_close_calls_inner_close(self):
        """Client.close() should call inner.close() if available."""
        mock_client = mock.MagicMock()
        mock_client.close = mock.AsyncMock()

        client = Client()
        client._inner = mock_client
        client._initialized = True

        asyncio.run(client.close())

        mock_client.close.assert_called_once()
        assert client._inner is None
        assert client._initialized is False

    def test_close_idempotent(self):
        """Client.close() should be safe to call multiple times."""
        mock_client = mock.MagicMock()
        mock_client.close = mock.AsyncMock()

        client = Client()
        client._inner = mock_client
        client._initialized = True

        # First close
        asyncio.run(client.close())
        assert client._inner is None
        assert client._initialized is False

        # Second close (should not raise)
        asyncio.run(client.close())
        assert client._inner is None
        assert client._initialized is False

    def test_async_context_manager_calls_close(self):
        """async with Client() should call close() on exit."""
        mock_client = mock.MagicMock()
        mock_client.init = mock.AsyncMock()
        mock_client.close = mock.AsyncMock()

        client = Client()
        client._inner = mock_client

        async def use_client():
            async with client:
                pass

        asyncio.run(use_client())
        mock_client.close.assert_called_once()


class TestModuleExports:
    """Test that ProviderRegistryWrapper and create_provider_registry are exported."""

    def test_all_includes_provider_registry(self):
        """__all__ should include ProviderRegistryWrapper and create_provider_registry."""
        import hyperinfer

        assert "ProviderRegistryWrapper" in hyperinfer.__all__
        assert "create_provider_registry" in hyperinfer.__all__


class TestCustomProviderNames:
    """Test custom provider name support."""

    def test_config_custom_default_provider(self):
        """Config should accept custom provider names."""
        config = Config(default_provider="llama")
        assert config.to_dict()["default_provider"] == "llama"
        assert config._default_provider == "llama"

    def test_client_custom_default_provider(self):
        """Client should accept custom provider names."""
        client = Client(default_provider="llama")
        assert client._config_dict["default_provider"] == "llama"

    def test_client_custom_model_aliases(self):
        """Client should accept model aliases with custom provider prefixes."""
        client = Client(model_aliases={"qwen-local": "llama/qwen3"})
        assert client._config_dict["model_aliases"] == {"qwen-local": "llama/qwen3"}

    def test_provider_registry_custom_name(self):
        """ProviderRegistryWrapper should register custom provider names."""
        pytest.importorskip("hyperinfer._hyperinfer")
        from hyperinfer._hyperinfer import ProviderRegistryWrapper

        registry = ProviderRegistryWrapper()
        registry.register_provider("llama", lambda req, key: {}, None)
        assert registry.contains("llama")
        assert not registry.contains("openai")
        # Should not raise, and should not overwrite "llama"
        registry.register_provider("openai", lambda req, key: {}, None)
        assert registry.contains("openai")


class TestNativeClientClose:
    """Test native HyperInferClient.close() method."""

    def test_close_uninitialized(self):
        """close() should work on an uninitialized client."""
        pytest.importorskip("hyperinfer._hyperinfer")
        from hyperinfer._hyperinfer import HyperInferClient

        client = HyperInferClient("redis://127.0.0.1:6379", None)

        async def _run():
            await client.close()

        # Should not raise
        asyncio.run(_run())

    def test_close_idempotent_uninitialized(self):
        """close() should be idempotent on an uninitialized client."""
        pytest.importorskip("hyperinfer._hyperinfer")
        from hyperinfer._hyperinfer import HyperInferClient

        client = HyperInferClient("redis://127.0.0.1:6379", None)

        async def _run():
            await client.close()
            await client.close()
            await client.close()

        # Multiple closes should not raise
        asyncio.run(_run())

    def test_close_after_init(self):
        """close() should work after init()."""
        pytest.importorskip("hyperinfer._hyperinfer")
        from hyperinfer._hyperinfer import HyperInferClient

        client = HyperInferClient("redis://127.0.0.1:6379", None)

        async def _run():
            try:
                await client.init()
            except RuntimeError as e:
                if any(
                    tok in str(e).lower() for tok in ("connect", "redis", "refused", "os error")
                ):
                    pytest.skip("Redis not available")
                raise
            await client.close()

        # Should not raise
        asyncio.run(_run())

    def test_close_idempotent_after_init(self):
        """close() should be idempotent after init()."""
        pytest.importorskip("hyperinfer._hyperinfer")
        from hyperinfer._hyperinfer import HyperInferClient

        client = HyperInferClient("redis://127.0.0.1:6379", None)

        async def _run():
            try:
                await client.init()
            except RuntimeError as e:
                if any(
                    tok in str(e).lower() for tok in ("connect", "redis", "refused", "os error")
                ):
                    pytest.skip("Redis not available")
                raise
            await client.close()
            await client.close()
            await client.close()

        # Multiple closes should not raise
        asyncio.run(_run())

    def test_chat_after_close_raises(self):
        """chat() after close() should raise RuntimeError."""
        pytest.importorskip("hyperinfer._hyperinfer")
        from hyperinfer._hyperinfer import HyperInferClient

        client = HyperInferClient("redis://127.0.0.1:6379", None)

        async def _run():
            try:
                await client.init()
            except RuntimeError as e:
                if any(
                    tok in str(e).lower() for tok in ("connect", "redis", "refused", "os error")
                ):
                    pytest.skip("Redis not available")
                raise
            await client.close()
            # chat() after close should raise
            with pytest.raises(RuntimeError, match="not initialized"):
                await client.chat("test-key", {"model": "gpt-4", "messages": []})

        asyncio.run(_run())

    def test_provider_registry_imports(self):
        """ProviderRegistryWrapper and create_provider_registry should be importable."""
        pytest.importorskip("hyperinfer._hyperinfer")
        import hyperinfer

        # Should be able to import from module
        registry = hyperinfer.create_provider_registry()
        assert registry is not None

        # Should be able to use ProviderRegistryWrapper type
        assert isinstance(registry, hyperinfer.ProviderRegistryWrapper)

    def test_client_with_provider_registry(self):
        """Client should accept provider_registry parameter."""
        pytest.importorskip("hyperinfer._hyperinfer")
        import hyperinfer

        registry = hyperinfer.create_provider_registry()
        client = hyperinfer.Client(provider_registry=registry)
        assert client._provider_registry is registry
