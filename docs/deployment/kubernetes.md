# Kubernetes Deployment (Helm)

HyperInfer ships a self-contained Helm chart in [`charts/hyperinfer`](https://github.com/AndroZa0812/HyperInfer/tree/main/charts/hyperinfer) for deploying `hyperinfer-server` (with the embedded Admin Dashboard) on Kubernetes.

## Prerequisites

- Kubernetes 1.24+ (or local Podman + `podman kube play` / `kind`)
- Helm 3.x

## Quick Install (Turnkey with Bundled Postgres & Redis)

```bash
helm install hyperinfer ./charts/hyperinfer \
  --namespace hyperinfer --create-namespace \
  --set secrets.adminToken="$(openssl rand -hex 32)" \
  --set secrets.mcpJwtSecret="$(openssl rand -hex 32)" \
  --set secrets.initialAdminEmail="admin@example.com" \
  --set secrets.initialAdminPassword="change-me-strong-password"
```

Port-forward to access the gateway and dashboard:

```bash
kubectl -n hyperinfer port-forward svc/hyperinfer 3000:3000
curl http://127.0.0.1:3000/healthz
```

## Quick Evaluation (Standalone In-Memory Mode)

For a single-pod evaluation deployment with no Postgres or Redis:

```bash
helm install hyperinfer ./charts/hyperinfer \
  --namespace hyperinfer --create-namespace \
  --set standalone=true
```

## Production Install (External Postgres, Redis & Existing Secret)

Create a Kubernetes Secret containing `ADMIN_TOKEN`, `MCP_JWT_SECRET`, `DATABASE_URL`, and `REDIS_URL`:

```bash
kubectl -n hyperinfer create secret generic hyperinfer-secrets \
  --from-literal=ADMIN_TOKEN="$(openssl rand -hex 32)" \
  --from-literal=MCP_JWT_SECRET="$(openssl rand -hex 32)" \
  --from-literal=DATABASE_URL="postgres://user:pass@pg.internal:5432/hyperinfer" \
  --from-literal=REDIS_URL="redis://redis.internal:6379"
```

Install with bundled databases disabled and Ingress + HPA enabled:

```bash
helm install hyperinfer ./charts/hyperinfer \
  --namespace hyperinfer --create-namespace \
  --set postgresql.enabled=false \
  --set redis.enabled=false \
  --set secrets.existingSecret=hyperinfer-secrets \
  --set config.allowedOrigins="https://gateway.example.com" \
  --set ingress.enabled=true \
  --set ingress.hosts[0].host="gateway.example.com" \
  --set autoscaling.enabled=true
```

## Testing Locally with Podman

You can validate the chart manifests and run the server locally using Podman:

```bash
# 1. Lint & render manifests
helm lint ./charts/hyperinfer --set standalone=true
helm template hyperinfer ./charts/hyperinfer \
  --set standalone=true \
  --set image.repository=localhost/hyperinfer-server \
  --set image.tag=local > /tmp/hyperinfer-k8s.yaml

# 2. Build local image with Podman and play the Kubernetes YAML
podman build -t localhost/hyperinfer-server:local .
podman kube play /tmp/hyperinfer-k8s.yaml
```

## Key Values

| Value | Default | Description |
|---|---|---|
| `standalone` | `false` | Run in single-pod in-memory mode (no Postgres/Redis) |
| `replicaCount` | `1` | Server replicas (ignored when `autoscaling.enabled=true`) |
| `image.repository` | `ghcr.io/androza0812/hyperinfer-server` | Container image repository |
| `image.tag` | `""` (chart `appVersion`) | Container image tag |
| `service.port` | `3000` | Service & container HTTP port (`/healthz` probe) |
| `postgresql.enabled` | `true` | Deploy bundled `postgres:16-alpine` StatefulSet |
| `redis.enabled` | `true` | Deploy bundled `redis:7-alpine` Deployment |
| `secrets.existingSecret` | `""` | Name of an existing Secret (skips creating one) |
| `ingress.enabled` | `false` | Expose via Kubernetes Ingress |
| `autoscaling.enabled` | `false` | Enable HorizontalPodAutoscaler |
