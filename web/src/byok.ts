export type LlmProvider = "anthropic" | "openai";

export interface ByokConfig {
  provider: LlmProvider;
  model: string;
  apiKey: string;
}

const STORAGE_KEY = "arena-byok-session";

export const DEFAULT_MODELS: Record<LlmProvider, string[]> = {
  anthropic: [
    "claude-sonnet-4-20250514",
    "claude-3-5-sonnet-20241022",
    "claude-3-5-haiku-20241022",
  ],
  openai: ["gpt-4o", "gpt-4o-mini", "o3-mini"],
};

export function loadByok(): ByokConfig {
  try {
    const raw = sessionStorage.getItem(STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<ByokConfig>;
      const provider: LlmProvider =
        parsed.provider === "openai" ? "openai" : "anthropic";
      return {
        provider,
        model: parsed.model || DEFAULT_MODELS[provider][0],
        apiKey: parsed.apiKey || "",
      };
    }
  } catch {
    /* Ignore restricted storage environments. */
  }
  return {
    provider: "anthropic",
    model: DEFAULT_MODELS.anthropic[0],
    apiKey: "",
  };
}

export function saveByok(config: ByokConfig) {
  try {
    if (!config.apiKey.trim()) {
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
  if (!cfg.apiKey.trim()) return {};
  return {
    "X-LLM-Provider": cfg.provider,
    "X-LLM-Model": cfg.model,
    "X-LLM-API-Key": cfg.apiKey.trim(),
  };
}
