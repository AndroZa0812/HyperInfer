{{/*
Expand the name of the chart.
*/}}
{{- define "hyperinfer.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a default fully qualified app name.
*/}}
{{- define "hyperinfer.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/*
Create chart name and version as used by the chart label.
*/}}
{{- define "hyperinfer.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Common labels
*/}}
{{- define "hyperinfer.labels" -}}
helm.sh/chart: {{ include "hyperinfer.chart" . }}
{{ include "hyperinfer.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{/*
Selector labels
*/}}
{{- define "hyperinfer.selectorLabels" -}}
app.kubernetes.io/name: {{ include "hyperinfer.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
ServiceAccount name
*/}}
{{- define "hyperinfer.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "hyperinfer.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/*
Secret name
*/}}
{{- define "hyperinfer.secretName" -}}
{{- if .Values.secrets.existingSecret }}
{{- .Values.secrets.existingSecret }}
{{- else }}
{{- include "hyperinfer.fullname" . }}
{{- end }}
{{- end }}

{{/*
Postgres service hostname
*/}}
{{- define "hyperinfer.postgresHost" -}}
{{- printf "%s-postgres" (include "hyperinfer.fullname" .) }}
{{- end }}

{{/*
Redis service hostname
*/}}
{{- define "hyperinfer.redisHost" -}}
{{- printf "%s-redis" (include "hyperinfer.fullname" .) }}
{{- end }}

{{/*
Computed DATABASE_URL
*/}}
{{- define "hyperinfer.databaseUrl" -}}
{{- if .Values.postgresql.enabled }}
{{- printf "postgres://%s:%s@%s:5432/%s" .Values.postgresql.auth.username .Values.postgresql.auth.password (include "hyperinfer.postgresHost" .) .Values.postgresql.auth.database }}
{{- else }}
{{- .Values.postgresql.externalUrl }}
{{- end }}
{{- end }}

{{/*
Computed REDIS_URL
*/}}
{{- define "hyperinfer.redisUrl" -}}
{{- if .Values.redis.enabled }}
{{- printf "redis://%s:6379" (include "hyperinfer.redisHost" .) }}
{{- else }}
{{- .Values.redis.externalUrl }}
{{- end }}
{{- end }}
