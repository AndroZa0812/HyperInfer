import type {
  User,
  CreateUserRequest,
  Team,
  ApiKey,
  CreateApiKeyOptions,
  CreateApiKeyResponse,
  UsageData,
  Deployment,
  CreateDeploymentRequest,
  ModelAlias,
  CreateModelAliasRequest,
  Quota,
  RoutingConfig,
  RoutingHealth,
  ServerConfig,
  McpUpstream,
  RegisterMcpUpstreamRequest,
  McpToolsResponse,
  McpTeamPolicy,
  CatalogResponse,
  OpenAiModelListResponse,
  UsageLogsFilter,
  UsageLogsPage,
  GatewaySettings,
  RedactionConfig,
  SemanticCacheConfig,
  TestRedactionResponse,
  AgentSession,
  AgentSessionsFilter,
  AgentSessionsPage,
  GatewayModel,
  GatewayModelWithGrants,
  CreateGatewayModelRequest,
  UpdateGatewayModelRequest,
  ModelAccessGrant,
  GrantInput,
  DiscoverModelsRequest,
  EnrichedDiscoveredModel,
  ProviderPresetsResponse,
  ProviderInstance,
  CreateProviderInstanceRequest,
  UpdateProviderInstanceRequest,
} from "./types";

const API_BASE = "/v1";

async function fetchApi<T>(path: string, options?: RequestInit): Promise<T> {
  const response = await fetch(`${API_BASE}${path}`, {
    ...options,
    credentials: "include",
    headers: {
      "Content-Type": "application/json",
      ...options?.headers,
    },
  });

  if (!response.ok) {
    let detail = "";
    try {
      const text = await response.text();
      if (text) {
        try {
          const parsed = JSON.parse(text);
          detail = parsed?.error?.message || parsed?.error || parsed?.message || text;
        } catch {
          detail = text;
        }
      }
    } catch {
      // Ignore unreadable error bodies
    }
    throw new Error(detail ? `API error: ${response.status}: ${detail}` : `API error: ${response.status}`);
  }

  if (response.status === 204) {
    return undefined as T;
  }

  return response.json();
}

export const api = {
  login: (email: string, password: string) =>
    fetchApi<User>("/auth/login", {
      method: "POST",
      body: JSON.stringify({ email, password }),
    }),

  logout: () => fetchApi<void>("/auth/logout", { method: "POST" }),

  changePassword: (currentPassword: string, newPassword: string) =>
    fetchApi<void>("/auth/change-password", {
      method: "POST",
      body: JSON.stringify({
        current_password: currentPassword,
        new_password: newPassword,
      }),
    }),

  me: () => fetchApi<User>("/auth/me"),

  getTeams: () => fetchApi<Team[]>("/teams"),
  getTeam: (id: string) => fetchApi<Team>(`/teams/${id}`),
  createTeam: (name: string, budget_cents: number) =>
    fetchApi<Team>("/teams", {
      method: "POST",
      body: JSON.stringify({ name, budget_cents }),
    }),
  updateTeam: (id: string, name: string, budget_cents: number) =>
    fetchApi<Team>(`/teams/${id}`, {
      method: "PUT",
      body: JSON.stringify({ name, budget_cents }),
    }),
  deleteTeam: (id: string) =>
    fetchApi<void>(`/teams/${id}`, { method: "DELETE" }),

  getUsers: (teamId?: string) => {
    const params = teamId ? `?team_id=${encodeURIComponent(teamId)}` : '';
    return fetchApi<User[]>(`/users${params}`);
  },
  createUser: (req: CreateUserRequest) =>
    fetchApi<User>("/users", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updateUserRole: (id: string, role: 'admin' | 'member') =>
    fetchApi<User>(`/users/${id}/role`, {
      method: "PUT",
      body: JSON.stringify({ role }),
    }),
  deleteUser: (id: string) =>
    fetchApi<void>(`/users/${id}`, { method: "DELETE" }),

  getModelAliases: (teamId: string) =>
    fetchApi<ModelAlias[]>(`/model_aliases?team_id=${encodeURIComponent(teamId)}`),
  createModelAlias: (req: CreateModelAliasRequest) =>
    fetchApi<ModelAlias>("/model_aliases", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  deleteModelAlias: (id: string) =>
    fetchApi<void>(`/model_aliases/${id}`, { method: "DELETE" }),

  getQuota: (teamId: string) => fetchApi<Quota>(`/quotas/${teamId}`),
  upsertQuota: (teamId: string, rpm_limit: number, tpm_limit: number) =>
    fetchApi<Quota>(`/quotas/${teamId}`, {
      method: "PUT",
      body: JSON.stringify({ rpm_limit, tpm_limit }),
    }),

  getKey: (id: string) => fetchApi<ApiKey>(`/api_keys/${id}`),
  revokeKey: (id: string) =>
    fetchApi<ApiKey>(`/api_keys/${id}/revoke`, { method: "POST" }),
  getKeys: (teamId?: string) => {
    const params = teamId ? `?team_id=${encodeURIComponent(teamId)}` : '';
    return fetchApi<ApiKey[]>(`/api_keys${params}`);
  },
  createKey: (teamId: string, name: string, opts?: CreateApiKeyOptions) =>
    fetchApi<CreateApiKeyResponse>("/api_keys", {
      method: "POST",
      body: JSON.stringify({ team_id: teamId, name, ...opts }),
    }),

  getUsage: (teamId?: string) => {
    const params = teamId ? `?team_id=${encodeURIComponent(teamId)}` : '';
    return fetchApi<UsageData>(`/usage/summary${params}`);
  },

  // Deployment management
  getDeployments: (model: string, isActive?: boolean) => {
    const params = new URLSearchParams({ model });
    if (isActive !== undefined) {
      params.set('is_active', isActive.toString());
    }
    return fetchApi<Deployment[]>(`/deployments?${params.toString()}`);
  },
  getDeployment: (id: string) => fetchApi<Deployment>(`/deployments/${id}`),
  createDeployment: (req: CreateDeploymentRequest) =>
    fetchApi<Deployment>("/deployments", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updateDeployment: (id: string, req: CreateDeploymentRequest) =>
    fetchApi<Deployment>(`/deployments/${id}`, {
      method: "PUT",
      body: JSON.stringify(req),
    }),
  deleteDeployment: (id: string) =>
    fetchApi<void>(`/deployments/${id}`, { method: "DELETE" }),

  getRoutingConfig: () => fetchApi<RoutingConfig>("/admin/routing/config"),
  updateRoutingConfig: (strategy: string) =>
    fetchApi<RoutingConfig>("/admin/routing/config", {
      method: "PUT",
      body: JSON.stringify({ strategy }),
    }),
  getRoutingHealth: () => fetchApi<RoutingHealth>("/admin/routing/health"),

  // Server runtime config / standalone detection (HYP-74)
  getServerConfig: () => fetchApi<ServerConfig>("/auth/config"),

  // MCP Gateway management (HYP-70)
  getMcpUpstreams: () => fetchApi<McpUpstream[]>("/admin/mcp/upstreams"),
  registerMcpUpstream: (req: RegisterMcpUpstreamRequest) =>
    fetchApi<McpUpstream>("/admin/mcp/upstreams", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  removeMcpUpstream: (name: string) =>
    fetchApi<void>(`/admin/mcp/upstreams/${encodeURIComponent(name)}`, {
      method: "DELETE",
    }),
  getMcpTools: () => fetchApi<McpToolsResponse>("/admin/mcp/tools"),
  getMcpTeamPolicy: (teamId: string) =>
    fetchApi<McpTeamPolicy>(`/admin/mcp/policies/${encodeURIComponent(teamId)}`),
  updateMcpTeamPolicy: (teamId: string, policy: McpTeamPolicy) =>
    fetchApi<McpTeamPolicy>(`/admin/mcp/policies/${encodeURIComponent(teamId)}`, {
      method: "PUT",
      body: JSON.stringify(policy),
    }),

  // Dynamic model catalog (HYP-77)
  getModels: (provider?: string) => {
    const params = provider ? `?provider=${encodeURIComponent(provider)}` : '';
    return fetchApi<OpenAiModelListResponse>(`/models${params}`);
  },
  getCatalog: (provider?: string, q?: string) => {
    const params = new URLSearchParams();
    if (provider) params.set('provider', provider);
    if (q) params.set('q', q);
    const qs = params.toString();
    return fetchApi<CatalogResponse>(`/admin/catalog${qs ? `?${qs}` : ''}`);
  },
  refreshCatalog: () =>
    fetchApi<{ status: string; source: string; updated_at_secs: number; count: number }>(
      "/admin/catalog/refresh",
      { method: "POST" },
    ),

  // Request Logs Explorer (HYP-71)
  getUsageLogs: (filter?: UsageLogsFilter) => {
    const params = new URLSearchParams();
    if (filter?.team_id) params.set('team_id', filter.team_id);
    if (filter?.api_key_id) params.set('api_key_id', filter.api_key_id);
    if (filter?.model) params.set('model', filter.model);
    if (filter?.status_code !== undefined) params.set('status_code', String(filter.status_code));
    if (filter?.cache_hit !== undefined) params.set('cache_hit', String(filter.cache_hit));
    if (filter?.from) params.set('from', filter.from);
    if (filter?.to) params.set('to', filter.to);
    if (filter?.limit !== undefined) params.set('limit', String(filter.limit));
    if (filter?.offset !== undefined) params.set('offset', String(filter.offset));
    const qs = params.toString();
    return fetchApi<UsageLogsPage>(`/usage/logs${qs ? `?${qs}` : ''}`);
  },

  // Gateway Plugins, Redaction & Semantic Cache (HYP-73)
  getGatewaySettings: () => fetchApi<GatewaySettings>("/admin/gateway/settings"),
  updateRedactionConfig: (config: RedactionConfig) =>
    fetchApi<RedactionConfig>("/admin/gateway/redaction", {
      method: "PUT",
      body: JSON.stringify(config),
    }),
  testRedaction: (sample: string) =>
    fetchApi<TestRedactionResponse>("/admin/gateway/redaction/test", {
      method: "POST",
      body: JSON.stringify({ sample }),
    }),
  updateCacheConfig: (config: SemanticCacheConfig) =>
    fetchApi<SemanticCacheConfig>("/admin/gateway/cache", {
      method: "PUT",
      body: JSON.stringify(config),
    }),

  // HyperCode Agent Sessions & Trajectory Observability (HYP-76)
  getAgentSessions: (filter?: AgentSessionsFilter) => {
    const params = new URLSearchParams();
    if (filter?.team_id) params.set("team_id", filter.team_id);
    if (filter?.user_id) params.set("user_id", filter.user_id);
    if (filter?.api_key_id) params.set("api_key_id", filter.api_key_id);
    if (filter?.status) params.set("status", filter.status);
    if (filter?.model) params.set("model", filter.model);
    if (filter?.limit !== undefined) params.set("limit", String(filter.limit));
    if (filter?.offset !== undefined) params.set("offset", String(filter.offset));
    const qs = params.toString();
    return fetchApi<AgentSessionsPage>(`/agent/sessions${qs ? `?${qs}` : ""}`);
  },
  getAgentSession: (id: string) =>
    fetchApi<AgentSession>(`/agent/sessions/${encodeURIComponent(id)}`),

  // Models & Access (HYP-105)
  getAdminModels: () => fetchApi<GatewayModelWithGrants[]>("/admin/models"),
  getAdminModel: (id: string) =>
    fetchApi<GatewayModelWithGrants>(`/admin/models/${encodeURIComponent(id)}`),
  createAdminModel: (req: CreateGatewayModelRequest) =>
    fetchApi<GatewayModelWithGrants>("/admin/models", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updateAdminModel: (id: string, req: UpdateGatewayModelRequest) =>
    fetchApi<GatewayModelWithGrants>(`/admin/models/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(req),
    }),
  deleteAdminModel: (id: string) =>
    fetchApi<void>(`/admin/models/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  setAdminModelGrants: (id: string, grants: GrantInput[]) =>
    fetchApi<ModelAccessGrant[]>(`/admin/models/${encodeURIComponent(id)}/grants`, {
      method: "PUT",
      body: JSON.stringify({ grants }),
    }),
  discoverProviderModels: (req: DiscoverModelsRequest) =>
    fetchApi<EnrichedDiscoveredModel[]>("/admin/catalog/discover", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  getProviderPresets: () =>
    fetchApi<ProviderPresetsResponse>("/admin/providers"),
  getProviderInstances: () => fetchApi<ProviderInstance[]>("/admin/provider-instances"),
  getProviderInstance: (id: string) =>
    fetchApi<ProviderInstance>(`/admin/provider-instances/${encodeURIComponent(id)}`),
  createProviderInstance: (req: CreateProviderInstanceRequest) =>
    fetchApi<ProviderInstance>("/admin/provider-instances", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  updateProviderInstance: (id: string, req: UpdateProviderInstanceRequest) =>
    fetchApi<ProviderInstance>(`/admin/provider-instances/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(req),
    }),
  deleteProviderInstance: (id: string) =>
    fetchApi<void>(`/admin/provider-instances/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  getTeamModels: (teamId: string) =>
    fetchApi<GatewayModel[]>(`/teams/${encodeURIComponent(teamId)}/models`),
};
