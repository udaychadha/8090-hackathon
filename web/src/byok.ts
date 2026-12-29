export type LlmProvider = "anthropic" | "openai";

export interface ByokConfig {
  provider: LlmProvider;
  model: string;
  apiKey: string;
}

const STORAGE_KEY = "arena-byok-session";

export function inferProviderFromKey(
  apiKey: string,
): LlmProvider | undefined {
  const trimmed = apiKey.trim();
  if (trimmed.startsWith("sk-ant-")) return "anthropic";
  if (trimmed.startsWith("sk-")) return "openai";
  return undefined;
}

export function loadByok(): ByokConfig {
  try {
    const raw = sessionStorage.getItem(STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<ByokConfig>;
      const apiKey = parsed.apiKey ?? "";
      const inferred = inferProviderFromKey(apiKey);
      const provider: LlmProvider =
        inferred ?? (parsed.provider === "anthropic" ? "anthropic" : "openai");
      return {
        provider,
        model: parsed.model ?? "",
        apiKey,
      };
    }
  } catch {
    /* Ignore restricted storage environments. */
  }
  return {
    provider: "openai",
    model: "",
    apiKey: "",
  };
}

export function saveByok(config: ByokConfig) {
  try {
    if (!config.apiKey.trim() && !config.model.trim()) {
      sessionStorage.removeItem(STORAGE_KEY);
    } else {
      sessionStorage.setItem(STORAGE_KEY, JSON.stringify(config));
    }
  } catch {
    /* Ignore restricted storage environments. */
  }
}

export function byokHeaders(): Record<string, string> {
  const cfg = loadByok();
  const apiKey = cfg.apiKey.trim();
  const model = cfg.model.trim();
  if (apiKey) {
    return {
      "X-LLM-Provider": inferProviderFromKey(apiKey) ?? cfg.provider,
      "X-LLM-API-Key": apiKey,
      ...(model ? { "X-LLM-Model": model } : {}),
    };
  }
  if (model) {
    return {
      "X-LLM-Provider": cfg.provider,
      "X-LLM-Model": model,
    };
  }
  return {};
}
