-- Provider instances: admin-configured upstream providers (the unit the
-- dashboard manages; deployments may reference one via
-- api_key_ref = 'provider-instance:<id>').
CREATE TABLE IF NOT EXISTS providers (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name VARCHAR(255) NOT NULL,
    preset_id VARCHAR(100),
    kind VARCHAR(20) NOT NULL CHECK (kind IN ('local', 'gateway', 'custom')),
    base_url TEXT NOT NULL,
    api_key_ref VARCHAR(512),
    headers JSONB,
    is_active BOOLEAN NOT NULL DEFAULT true,
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
);

-- Case-insensitive name uniqueness ('Ollama' and 'ollama' cannot coexist).
CREATE UNIQUE INDEX IF NOT EXISTS providers_lower_name_key
    ON providers (LOWER(name));

CREATE INDEX IF NOT EXISTS idx_providers_kind ON providers(kind);
CREATE INDEX IF NOT EXISTS idx_providers_is_active ON providers(is_active);
CREATE INDEX IF NOT EXISTS idx_providers_preset_id ON providers(preset_id);

CREATE OR REPLACE FUNCTION update_updated_at_column()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS update_providers_updated_at ON providers;

CREATE TRIGGER update_providers_updated_at
    BEFORE UPDATE ON providers
    FOR EACH ROW
    EXECUTE FUNCTION update_updated_at_column();
