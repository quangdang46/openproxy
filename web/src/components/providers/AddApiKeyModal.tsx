"use client";

import { useEffect, useState } from "react";
import { translate } from "@/i18n/runtime";
import type { ChangeEvent } from "react";
import { Button, Badge, Input, Modal, Select } from "@/shared/components";
import { planBulkAdd } from "@/shared/utils/bulkAdd";
import { AI_PROVIDERS } from "@/shared/constants/providers";
import type { ProviderRegionConfig } from "@/shared/constants/providers";
import type { Provider } from "@/types";

interface ProxyPool {
  id: string;
  name: string;
}

interface AddApiKeyModalProps {
  isOpen: boolean;
  provider?: string;
  providerName?: string;
  isCompatible?: boolean;
  isAnthropic?: boolean;
  authType?: string;
  authHint?: string;
  website?: string;
  proxyPools?: ProxyPool[];
  /** Error message from parent failed save (9router parity). */
  error?: string;
  /** Connection names already saved — used to gap-fill bulk names (9router parity). */
  existingNames?: string[];
  onSave: (data: any) => Promise<void>;
  onBulkDone?: () => void;
  onClose: () => void;
}

export default function AddApiKeyModal({ isOpen, provider, providerName, isCompatible, isAnthropic, authType, authHint, website, proxyPools, onSave, onBulkDone, onClose, error, existingNames }: AddApiKeyModalProps): React.ReactNode {
  const NONE_PROXY_POOL_VALUE = "__none__";
  const isOllamaLocal = provider === "ollama-local";
  const isCookie = authType === "cookie";
  const isAzure = provider === "azure";
  const isCloudflareAi = provider === "cloudflare-ai";
  const providerCfg = (provider ? AI_PROVIDERS[provider] : undefined) as (Provider & ProviderRegionConfig) | undefined;
  const providerRegions = providerCfg?.regions || null;
  const defaultRegion = providerCfg?.defaultRegion || providerRegions?.[0]?.id || "";
  const isXaiApiKey = provider === "xai" && !isCookie;
  const isAwsCredentialForm = providerCfg?.credentialForm === "aws";
  const credentialLabel = isCookie ? "Cookie Value" : isAwsCredentialForm ? "AWS Secret Access Key" : "API Key";
  const credentialPlaceholder = isCookie
    ? (provider === "grok-web" ? "sso=xxxxx... or just the raw value" : "eyJhbGciOi...")
    : (isXaiApiKey ? "xai-..." : "");

  const [formData, setFormData] = useState({
    name: "",
    apiKey: "",
    defaultModel: "",
    priority: 1,
    proxyPoolId: NONE_PROXY_POOL_VALUE,
    ollamaHostUrl: "",
  });
  const [azureData, setAzureData] = useState({
    azureEndpoint: "",
    apiVersion: "2024-10-01-preview",
    deployment: "",
    organization: "",
  });
  const [cloudflareData, setCloudflareData] = useState({ accountId: "" });
  const [awsData, setAwsData] = useState({
    profile: "",
    region: "us-east-1",
    accessKeyId: "",
    sessionToken: "",
  });
  const [region, setRegion] = useState<string>(defaultRegion);
  const [validating, setValidating] = useState<boolean>(false);
  const [validationResult, setValidationResult] = useState<"success" | "failed" | null>(null);
  const [saving, setSaving] = useState<boolean>(false);
  const [cliDetecting, setCliDetecting] = useState<boolean>(false);
  const [cliDetectError, setCliDetectError] = useState<string | null>(null);

  // 9router AddApiKeyModal handleCommandCodeAutoImport: pulls the API key from
  // the Command Code CLI's local auth.json via the backend auto-import route.
  const handleCommandCodeAutoImport = async (): Promise<void> => {
    setCliDetecting(true);
    setCliDetectError(null);
    try {
      const res = await fetch("/api/oauth/commandcode/auto-import");
      const data = await res.json();
      if (data.found && data.apiKey) {
        setFormData((prev) => ({
          ...prev,
          name: prev.name || data.userName || data.keyName || "CommandCode CLI",
          apiKey: data.apiKey,
        }));
      } else {
        setCliDetectError(data.error || "Could not find Command Code credentials");
      }
    } catch {
      setCliDetectError("Failed to auto-import from Command Code CLI");
    } finally {
      setCliDetecting(false);
    }
  };

  // One modal instance serves every provider, so `useState` alone seeds the
  // region for whichever provider was on screen at mount. Without the re-seed
  // the Select keeps the previously-opened provider's region — or none at all,
  // which buildProviderSpecificData then drops, leaving the connection without
  // a cluster.
  useEffect(() => {
    setRegion(defaultRegion);
  }, [defaultRegion]);

  // Bulk add: one key per line. Cloudflare uses name|apiKey|accountId.
  // Skipped for Azure/Ollama/xAI single-key flows that need extra fields.
  const supportsBulk = !isOllamaLocal && !isAzure && !isXaiApiKey;
  const bulkPlaceholder = isCloudflareAi
    ? `name1|sk-key1|acc123456\nname2|sk-key2|def789012\nsk-key-only-auto-named`
    : `prod|sk-aaa...\nstaging|sk-bbb...\nsk-ccc...`;
  const [mode, setMode] = useState<"single" | "bulk">("single");
  const [bulkText, setBulkText] = useState<string>("");
  const [bulkResult, setBulkResult] = useState<{ success: number; failed: number; error?: string } | null>(null);

  const handleBulkSubmit = async (): Promise<void> => {
    if (!provider) return;
    const lines = bulkText.split("\n");
    if (!lines.length) return;
    // Plan collision-free names against existing connections so a generated
    // "Key N" never matches a saved name (which the backend would upsert /
    // overwrite instead of inserting). See bulkAdd.ts for the full rationale.
    const plan = planBulkAdd(lines, existingNames, { isCloudflareAi });
    if (!plan.length) return;
    setSaving(true);
    setBulkResult(null);
    let success = 0;
    let failed = 0;
    let firstError: string | undefined;
    // POST directly: onSave from the parent closes the modal on success which
    // would interrupt the loop. The parent should refresh on onClose.
    for (const entry of plan) {
      try {
        // Validate each key before saving so bulk-added connections get a
        // real status (active/unknown) like single adds, instead of a
        // hardcoded "unknown" that never flips until a manual test.
        let isValid = false;
        try {
          const vres = await fetch("/api/providers/validate", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ provider, apiKey: entry.apiKey }),
          });
          const vdata = await vres.json().catch(() => ({}));
          isValid = !!vdata.valid;
        } catch {
          isValid = false;
        }
        const res = await fetch("/api/providers", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            provider,
            name: entry.name,
            apiKey: entry.apiKey,
            priority: 1,
            testStatus: isValid ? "active" : "unknown",
            ...(entry.providerSpecificData ? { providerSpecificData: entry.providerSpecificData } : {}),
          }),
        });
        if (res.ok) {
          success++;
        } else {
          failed++;
          // Surface the server's reason (e.g. a 409 PROVIDER_NAME_CONFLICT)
          // once, so a refused overwrite is not just a silent "failed".
          if (!firstError) {
            const data = await res.json().catch(() => ({}));
            firstError =
              (data as { error?: string }).error ||
              translate("Failed to add {0} ({1})", entry.name, res.status);
          }
        }
      } catch {
        failed++;
      }
    }
    setSaving(false);
    setBulkResult({ success, failed, error: firstError });
    if (success > 0 && onBulkDone) onBulkDone();
  };

  const buildProviderSpecificData = (): any => {
    if (isOllamaLocal && formData.ollamaHostUrl.trim()) {
      return { baseUrl: formData.ollamaHostUrl.trim() };
    }
    if (isAzure) {
      return {
        azureEndpoint: azureData.azureEndpoint,
        apiVersion: azureData.apiVersion,
        deployment: azureData.deployment,
        organization: azureData.organization,
      };
    }
    if (isCloudflareAi) {
      return { accountId: cloudflareData.accountId };
    }
    if (isAwsCredentialForm) {
      // 9router registry bedrock.js providerSpecificData: profile wins over
      // static keys; region/accessKeyId/sessionToken are all optional except
      // in their respective modes (validated server-side).
      const psd: Record<string, string> = {};
      if (awsData.profile.trim()) psd.profile = awsData.profile.trim();
      if (awsData.region.trim()) psd.region = awsData.region.trim();
      if (awsData.accessKeyId.trim()) psd.accessKeyId = awsData.accessKeyId.trim();
      if (awsData.sessionToken.trim()) psd.sessionToken = awsData.sessionToken.trim();
      return Object.keys(psd).length ? psd : undefined;
    }
    if (providerRegions && region) {
      return { region };
    }
    return undefined;
  };

  const handleValidate = async (): Promise<void> => {
    setValidating(true);
    try {
      const res = await fetch("/api/providers/validate", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider, apiKey: formData.apiKey, providerSpecificData: buildProviderSpecificData() }),
      });
      const data = await res.json();
      setValidationResult(data.valid ? "success" : "failed");
    } catch {
      setValidationResult("failed");
    } finally {
      setValidating(false);
    }
  };

  // AWS profile/SSO mode needs no API key — the credential lives in the
  // local AWS config (9router apiKeyOptionalWith: "profile").
  const awsProfileMode =
    isAwsCredentialForm && !!awsData.profile.trim();
  const apiKeySatisfied = !isOllamaLocal && (formData.apiKey || awsProfileMode);

  const handleSubmit = async (): Promise<void> => {
    if (!provider) return;
    if (!isOllamaLocal && !apiKeySatisfied) return;
    if (!isOllamaLocal) {
      // Non-ollama providers require a name
      if (!formData.name) return;
    }
    if (isCompatible && !formData.defaultModel.trim()) return;

    setSaving(true);
    try {
      let isValid = false;
      try {
        setValidating(true);
        setValidationResult(null);
        const res = await fetch("/api/providers/validate", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ provider, apiKey: formData.apiKey, providerSpecificData: buildProviderSpecificData() }),
        });
        const data = await res.json();
        isValid = !!data.valid;
        setValidationResult(isValid ? "success" : "failed");
      } catch {
        setValidationResult("failed");
      } finally {
        setValidating(false);
      }

      await onSave({
        name: formData.name || (isOllamaLocal ? "Ollama Local" : ""),
        apiKey: formData.apiKey,
        defaultModel: isCompatible ? formData.defaultModel.trim() : undefined,
        priority: formData.priority,
        proxyPoolId: formData.proxyPoolId === NONE_PROXY_POOL_VALUE ? null : formData.proxyPoolId,
        testStatus: isValid ? "active" : "unknown",
        providerSpecificData: buildProviderSpecificData()
      });
    } finally {
      setSaving(false);
    }
  };

  if (!provider) return null;

  return (
    <Modal isOpen={isOpen} title={`${translate("Add")} ${providerName || provider} ${translate(credentialLabel)}`} onClose={onClose}>
      <div className="flex flex-col gap-4">
        {supportsBulk && (
          <div className="flex gap-2">
            <Button
              size="sm"
              variant={mode === "single" ? "primary" : "ghost"}
              onClick={() => {
                setMode("single");
                setBulkResult(null);
              }}
            >
              Single
            </Button>
            <Button
              size="sm"
              variant={mode === "bulk" ? "primary" : "ghost"}
              onClick={() => {
                setMode("bulk");
                setBulkResult(null);
              }}
            >
              Bulk Add
            </Button>
          </div>
        )}

        {supportsBulk && mode === "bulk" && (
          <div className="flex flex-col gap-3">
            <p className="text-xs text-text-muted">
              {isCloudflareAi
                ? <>One key per line. Format: <code>name|apiKey|accountId</code> or just <code>apiKey</code> (auto-named by index).</>
                : <>One key per line. Format: <code>name|apiKey</code> or just <code>apiKey</code> (auto-named by index).</>
              }
            </p>
            <textarea aria-label="API keys"
              className="w-full rounded border border-accent/30 bg-sidebar p-2 text-sm font-mono resize-y min-h-[140px] focus:outline-none focus:ring-1 focus:ring-primary"
              placeholder={bulkPlaceholder}
              value={bulkText}
              onChange={(e: ChangeEvent<HTMLTextAreaElement>) => setBulkText(e.target.value)}
            />
            {bulkResult && (
              <div
                role="status"
                className={`text-sm font-medium ${
                  bulkResult.failed > 0 ? "text-yellow-800 dark:text-yellow-400" : "text-green-800 dark:text-green-400"
                }`}
              >
                ✓ {bulkResult.success} added
                {bulkResult.failed > 0 ? <>, ✗ {bulkResult.failed} failed</> : ""}
              </div>
            )}
            {bulkResult?.error && (
              <p role="alert" className="text-xs text-red-700 dark:text-red-400 break-words">{bulkResult.error}</p>
            )}
            <div className="flex gap-2">
              <Button onClick={() => void handleBulkSubmit()} fullWidth disabled={saving || !bulkText.trim()}>
                {saving ? "Adding..." : "Add All Keys"}
              </Button>
              <Button onClick={onClose} variant="ghost" fullWidth>
                Close
              </Button>
            </div>
          </div>
        )}

        {(!supportsBulk || mode === "single") && (
          <>
        <Input
          label="Name"
          value={formData.name}
          onChange={(e: ChangeEvent<HTMLInputElement>) => setFormData({ ...formData, name: e.target.value })}
          placeholder={isOllamaLocal ? "Ollama Local" : "Production Key"}
        />
        {isOllamaLocal && (
          <div className="flex gap-2">
            <Input
              label="Ollama Host URL"
              value={formData.ollamaHostUrl}
              onChange={(e: ChangeEvent<HTMLInputElement>) => setFormData({ ...formData, ollamaHostUrl: e.target.value })}
              placeholder="http://localhost:11434"
              className="flex-1"
            />
            <div className="pt-6">
              <Button onClick={handleValidate} disabled={validating || saving} variant="secondary">
                {validating ? "Checking..." : "Check"}
              </Button>
            </div>
          </div>
        )}
        {provider === "commandcode" && (
          <div className="flex items-center justify-between p-3 rounded bg-accent/10 border border-accent/20">
            <div>
              <div className="text-xs font-medium text-text">Command Code CLI detected?</div>
              <div className="text-xs text-text-muted">Import API key directly from ~/.commandcode/auth.json</div>
              {cliDetectError && <div role="alert" className="text-xs text-red-700 dark:text-red-400 mt-1">{cliDetectError}</div>}
            </div>
            <Button
              size="sm"
              variant="secondary"
              onClick={() => void handleCommandCodeAutoImport()}
              disabled={cliDetecting || saving}
            >
              {cliDetecting ? "Importing..." : "Import from CLI"}
            </Button>
          </div>
        )}
        {!isOllamaLocal && (
          <div className="flex gap-2">
            <Input
              label={credentialLabel}
              type={isCookie ? "text" : "password"}
              value={formData.apiKey}
              onChange={(e: ChangeEvent<HTMLInputElement>) => setFormData({ ...formData, apiKey: e.target.value })}
              placeholder={isAwsCredentialForm ? (awsProfileMode ? "(not needed in profile mode)" : "AWS secret access key") : credentialPlaceholder}
              className="flex-1"
            />
            <div className="pt-6">
              <Button onClick={handleValidate} disabled={(!formData.apiKey && !awsProfileMode) || validating || saving} variant="secondary">
                {validating ? "Checking..." : "Check"}
              </Button>
            </div>
          </div>
        )}
        {isAwsCredentialForm && (
          <div className="bg-sidebar/50 p-4 rounded-lg border border-accent/20 flex flex-col gap-3">
            <h3 className="font-semibold text-sm">AWS Bedrock Credentials</h3>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <Input
                label="Profile"
                value={awsData.profile}
                onChange={(e: ChangeEvent<HTMLInputElement>) => setAwsData({ ...awsData, profile: e.target.value })}
                placeholder="default"
              />
              <Input
                label="Region"
                value={awsData.region}
                onChange={(e: ChangeEvent<HTMLInputElement>) => setAwsData({ ...awsData, region: e.target.value })}
                placeholder="us-east-1"
              />
            </div>
            <Input
              label="Access Key ID"
              value={awsData.accessKeyId}
              onChange={(e: ChangeEvent<HTMLInputElement>) => setAwsData({ ...awsData, accessKeyId: e.target.value })}
              placeholder="AKIA… / ASIA…"
            />
            <Input
              label="Session Token"
              type="password"
              value={awsData.sessionToken}
              onChange={(e: ChangeEvent<HTMLInputElement>) => setAwsData({ ...awsData, sessionToken: e.target.value })}
              placeholder="(temporary ASIA… keys only)"
            />
            <p className="text-xs text-text-muted leading-relaxed">
              SSO / profile (recommended): fill in <b>Profile</b> and <b>Region</b>, leave the secret access key empty, then run{" "}
              <code>aws sso login --profile &lt;name&gt;</code> — credentials refresh automatically.{" "}
              Static keys: the AWS secret access key goes in the API key field above, the key id in <b>Access Key ID</b>, and{" "}
              <b>Session Token</b> for temporary (ASIA…) keys. A profile, if set, takes precedence over static keys.
            </p>
          </div>
        )}
        {isCookie && authHint && (
          <p className="text-xs text-text-muted">
            {authHint}
            {website && (
              <>
                {" "}
                <a href={website} target="_blank" rel="noopener noreferrer" className="text-primary underline">
                  Open {website.replace(/^https?:\/\//, "")}
                </a>
              </>
            )}
          </p>
        )}
        {isOllamaLocal && (
          <p className="text-xs text-text-muted">
            Leave blank to use <code>http://localhost:11434</code>. For remote Ollama, enter the full host URL (e.g. <code>http://192.168.1.10:11434</code>).
          </p>
        )}
        {validationResult && (
          <Badge variant={validationResult === "success" ? "success" : "error"}>
            {validationResult === "success" ? "Valid" : "Invalid"}
          </Badge>
        )}
        {isCompatible && (
          <Input
            label="Default Model"
            value={formData.defaultModel}
            onChange={(e: ChangeEvent<HTMLInputElement>) => setFormData({ ...formData, defaultModel: e.target.value })}
            placeholder={isAnthropic ? "claude-3-5-sonnet-latest" : "gpt-4o"}
          />
        )}
        {isCompatible && (
          <p className="text-xs text-text-muted">
            Enter the model ID exactly as your compatible endpoint expects it. This model will be saved as the connection default.
          </p>
        )}
        {isXaiApiKey && (
          <div className="bg-sidebar/50 p-4 rounded-lg border border-accent/20">
            <h3 className="font-semibold mb-3 text-sm">xAI API Key</h3>
            <p className="text-xs text-text-muted leading-relaxed">
              Use a direct xAI API key from <a href="https://console.x.ai" target="_blank" rel="noopener noreferrer" className="text-primary underline">console.x.ai</a>.
              This is separate from Grok Build OAuth.
            </p>
          </div>
        )}
        {isCloudflareAi && (
          <div className="bg-sidebar/50 p-4 rounded-lg border border-accent/20">
            <h3 className="font-semibold mb-3 text-sm">Cloudflare Workers AI</h3>
            <Input
              label="Account ID"
              value={cloudflareData.accountId}
              onChange={(e: ChangeEvent<HTMLInputElement>) => setCloudflareData({ ...cloudflareData, accountId: e.target.value })}
              placeholder="abc123def456..."
            />
            <p className="text-xs text-text-muted mt-2">
              Find your Account ID in the right sidebar of <a href="https://dash.cloudflare.com" target="_blank" rel="noopener noreferrer" className="text-primary underline">dash.cloudflare.com</a>
            </p>
          </div>
        )}
        {providerRegions && (
          <Select
            label="Region"
            value={region}
            onChange={(e: ChangeEvent<HTMLSelectElement>) => setRegion(e.target.value)}
            options={providerRegions.map((r) => ({ value: r.id, label: r.label }))}
          />
        )}
        {isAzure && (
          <div className="bg-sidebar/50 p-4 rounded-lg border border-accent/20">
            <h3 className="font-semibold mb-3 text-sm">Azure OpenAI Configuration</h3>
            <div className="flex flex-col gap-3">
              <Input
                label="Azure Endpoint"
                value={azureData.azureEndpoint}
                onChange={(e: ChangeEvent<HTMLInputElement>) => setAzureData({ ...azureData, azureEndpoint: e.target.value })}
                placeholder="https://your-resource.openai.azure.com"
              />
              <Input
                label="Deployment Name"
                value={azureData.deployment}
                onChange={(e: ChangeEvent<HTMLInputElement>) => setAzureData({ ...azureData, deployment: e.target.value })}
                placeholder="gpt-4"
              />
              <Input
                label="API Version"
                value={azureData.apiVersion}
                onChange={(e: ChangeEvent<HTMLInputElement>) => setAzureData({ ...azureData, apiVersion: e.target.value })}
                placeholder="2024-10-01-preview"
              />
              <Input
                label="Organization"
                value={azureData.organization}
                onChange={(e: ChangeEvent<HTMLInputElement>) => setAzureData({ ...azureData, organization: e.target.value })}
                placeholder="Organization ID"
              />
            </div>
          </div>
        )}

        <Input
          label="Priority"
          type="number"
          value={formData.priority}
          onChange={(e: ChangeEvent<HTMLInputElement>) => setFormData({ ...formData, priority: Number.parseInt(e.target.value) || 1 })}
        />

        <Select
          label="Proxy Pool"
          value={formData.proxyPoolId}
          onChange={(e: ChangeEvent<HTMLSelectElement>) => setFormData({ ...formData, proxyPoolId: e.target.value })}
          options={[
            { value: NONE_PROXY_POOL_VALUE, label: "None" },
            ...(proxyPools || []).map((pool) => ({ value: pool.id, label: pool.name })),
          ]}
          placeholder="None"
        />

        {(proxyPools || []).length === 0 && (
          <p className="text-xs text-text-muted">
            No active proxy pools available. Create one in Proxy Pools page first.
          </p>
        )}

        {error && (
          <p role="alert" className="text-xs text-red-700 dark:text-red-400 break-words">{error}</p>
        )}

        <p className="text-xs text-text-muted">
          Legacy manual proxy fields are still accepted by API for backward compatibility.
        </p>

        <div className="flex gap-2">
          <Button onClick={handleSubmit} fullWidth disabled={saving || (!isOllamaLocal && (!formData.name || !apiKeySatisfied)) || (isCompatible && !formData.defaultModel.trim()) || (isAzure && (!azureData.azureEndpoint || !azureData.deployment || !azureData.organization)) || (isCloudflareAi && !cloudflareData.accountId)}>
            {saving ? "Saving..." : "Save"}
          </Button>
          <Button onClick={onClose} variant="ghost" fullWidth>
            Cancel
          </Button>
        </div>
          </>
        )}
      </div>
    </Modal>
  );
}
