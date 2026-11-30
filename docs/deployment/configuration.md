# Configuration Reference

## Server Environment Variables

| Variable | Required | Default | Description |
|----------|----------|---------|-------------|
| `DATABASE_URL` | Yes | — | PostgreSQL connection string |
| `REDIS_URL` | Yes | — | Redis connection string |
| `JWT_SECRET` | Yes | — | Secret key for JWT signing |
| `INITIAL_ADMIN_EMAIL` | No | `admin@hyperinfer.dev` | First-run admin email |
| `INITIAL_ADMIN_PASSWORD` | No | `admin` | First-run admin password |
| `ENABLE_DOCS` | No | `false` | Enable Swagger UI at `/docs` |
| `SERVER_HOST` | No | `0.0.0.0` | Server bind address |
| `SERVER_PORT` | No | `8080` | Server bind port |
| `ALLOW_LOCALHOST_UPSTREAMS` | No | `false` | Allow routing to local LLM servers (localhost, 127.0.0.1, [::1]) |

> **Security Note:** Setting `ALLOW_LOCALHOST_UPSTREAMS=true` relaxes SSRF loopback filtering, permitting upstream URLs targeting `localhost`, `127.0.0.1`, and `[::1]`. This is useful for routing to local inference servers such as llama-server, Ollama, vLLM, or LM Studio. Private, link-local, and cloud metadata IP ranges (e.g., `169.254.169.254`) remain blocked. Do not enable in untrusted multi-tenant production environments.

## Client Configuration

When using `hyperinfer-client`, configuration is loaded from Redis via the control plane. The `Config` struct supports:
- API key management
- Model alias definitions
- Provider selection
- Rate limit overrides
