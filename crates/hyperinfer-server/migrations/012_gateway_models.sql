-- Gateway models: virtual model names that map to real provider models
CREATE TABLE IF NOT EXISTS gateway_models (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name VARCHAR(255) NOT NULL UNIQUE,
    display_name VARCHAR(255),
    target_model VARCHAR(255) NOT NULL,
    provider VARCHAR(50) NOT NULL,
    visibility VARCHAR(20) NOT NULL DEFAULT 'public' CHECK (visibility IN ('public', 'restricted')),
    is_active BOOLEAN NOT NULL DEFAULT true,
    deployment_ids JSONB NOT NULL DEFAULT '[]',
    aliases JSONB NOT NULL DEFAULT '[]',
    description TEXT,
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_gateway_models_name ON gateway_models(name);
CREATE INDEX IF NOT EXISTS idx_gateway_models_target_model ON gateway_models(target_model);
CREATE INDEX IF NOT EXISTS idx_gateway_models_visibility ON gateway_models(visibility);
CREATE INDEX IF NOT EXISTS idx_gateway_models_is_active ON gateway_models(is_active);

CREATE OR REPLACE FUNCTION update_updated_at_column()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER update_gateway_models_updated_at
    BEFORE UPDATE ON gateway_models
    FOR EACH ROW
    EXECUTE FUNCTION update_updated_at_column();

-- Access grants for restricted gateway models
CREATE TABLE IF NOT EXISTS model_access_grants (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    model_id UUID NOT NULL REFERENCES gateway_models(id) ON DELETE CASCADE,
    principal_type VARCHAR(20) NOT NULL CHECK (principal_type IN ('team', 'user', 'api_key')),
    principal_id UUID NOT NULL,
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
    UNIQUE(model_id, principal_type, principal_id)
);

CREATE INDEX IF NOT EXISTS idx_model_access_grants_model_id ON model_access_grants(model_id);
CREATE INDEX IF NOT EXISTS idx_model_access_grants_principal ON model_access_grants(principal_type, principal_id);
