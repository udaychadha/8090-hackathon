import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { MemoryRouter, Route, Routes, useParams } from "react-router-dom";
import { NewRunPage } from "../src/pages/Runs";

afterEach(() => {
  vi.unstubAllGlobals();
  sessionStorage.clear();
});
function Destination() {
  return <p>Opened {useParams().runId}</p>;
}
function page() {
  render(
    <MemoryRouter initialEntries={["/new"]}>
      <Routes>
        <Route path="/new" element={<NewRunPage />} />
        <Route path="/runs/:runId" element={<Destination />} />
      </Routes>
    </MemoryRouter>,
  );
}
function modelsResponse(body: object) {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "Content-Type": "application/json" },
  });
}
describe("paper submission", () => {
  it("rejects non-PDF and over-limit files before sending anything", async () => {
    const fetch = vi.fn(async (path: string) => {
      if (path === "/api/llm/models") {
        return modelsResponse({
          source: "byok_required",
          providers: [],
          models: [],
          configured_roles: {},
          default_provider: null,
          default_model: null,
        });
      }
      throw new Error(`Unexpected fetch to ${path}`);
    });
    vi.stubGlobal("fetch", fetch);
    page();
    await waitFor(() =>
      expect(fetch).toHaveBeenCalledWith("/api/llm/models", expect.anything()),
    );
    fireEvent.change(screen.getByLabelText("Choose paper PDF"), {
      target: { files: [new File(["text"], "idea.csv")] },
    });
    expect(screen.getByRole("alert")).toHaveTextContent("Choose a PDF file.");
    expect(
      screen.getByRole("button", { name: "▷ Test in arena" }),
    ).toBeDisabled();
    const large = new File(["pdf"], "large.pdf");
    Object.defineProperty(large, "size", { value: 30_000_001 });
    fireEvent.change(screen.getByLabelText("Choose paper PDF"), {
      target: { files: [large] },
    });
    expect(screen.getByRole("alert")).toHaveTextContent("30 MB or smaller");
    expect(
      fetch.mock.calls.some(([path]) => path === "/api/runs"),
    ).toBe(false);
  });
  it("posts the selected PDF once and navigates using the durable run ID", async () => {
    let sent: FormData | undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string, init: RequestInit) => {
        if (path === "/api/llm/models") {
          return modelsResponse({
            source: "server_env",
            providers: ["openai"],
            models: [
              { provider: "openai", id: "gpt-6-astra", label: "gpt-6-astra" },
              { provider: "openai", id: "gpt-6.1-sol", label: "gpt-6.1-sol" },
            ],
            configured_roles: {
              extractor: "openai:gpt-6-astra",
              worker: "openai:gpt-6.1-sol",
            },
            default_provider: "openai",
            default_model: "gpt-6.1-sol",
          });
        }
        expect(path).toBe("/api/runs");
        expect(init.method).toBe("POST");
        sent = init.body as FormData;
        return new Response(JSON.stringify({ run_id: "r_acceptance" }), {
          status: 202,
          headers: { "Content-Type": "application/json" },
        });
      }),
    );
    page();
    const file = new File(["%PDF-1.7"], "source.pdf", {
      type: "application/pdf",
    });
    fireEvent.change(screen.getByLabelText("Choose paper PDF"), {
      target: { files: [file] },
    });
    fireEvent.click(screen.getByRole("button", { name: "▷ Test in arena" }));
    await screen.findByText("Opened r_acceptance");
    expect(sent?.get("pdf")).toBe(file);
  });
  it("keeps the selected paper and surfaces an API conflict without claiming a run", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/llm/models") {
          return modelsResponse({
            source: "byok_required",
            providers: [],
            models: [],
            configured_roles: {},
            default_provider: null,
            default_model: null,
          });
        }
        return new Response(
          JSON.stringify({ detail: "A local run is already active" }),
          { status: 409, headers: { "Content-Type": "application/json" } },
        );
      }),
    );
    page();
    fireEvent.change(screen.getByLabelText("Choose paper PDF"), {
      target: { files: [new File(["pdf"], "source.pdf")] },
    });
    fireEvent.click(screen.getByRole("button", { name: "▷ Test in arena" }));
    await waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent(
        "A local run is already active",
      ),
    );
    expect(screen.getByText("source.pdf")).toBeVisible();
    expect(
      screen.getByRole("button", { name: "▷ Test in arena" }),
    ).toBeEnabled();
  });

  it("loads models from the BYOK key without hardcoded gpt-4o defaults and sends the selected model", async () => {
    const calls: { path: string; headers: Record<string, string> }[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string, init?: RequestInit) => {
        const hdrs = (init?.headers ?? {}) as Record<string, string>;
        calls.push({ path, headers: hdrs });
        if (path === "/api/llm/models") {
          if (hdrs["X-LLM-API-Key"] === "sk-live-test-key") {
            return modelsResponse({
              source: "byok",
              providers: ["openai"],
              models: [
                { provider: "openai", id: "gpt-6.1-sol", label: "gpt-6.1-sol" },
                { provider: "openai", id: "gpt-6-astra", label: "gpt-6-astra" },
              ],
              configured_roles: {},
              default_provider: "openai",
              default_model: "gpt-6.1-sol",
            });
          }
          return modelsResponse({
            source: "byok_required",
            providers: [],
            models: [],
            configured_roles: {},
            default_provider: null,
            default_model: null,
          });
        }
        if (path === "/api/intake") {
          return new Response(
            JSON.stringify({
              session_id: "in_test",
              reply: "Drafted vol-scaled trend spec.",
              questions: [],
              ready: true,
              spec_id: "spec_123",
              spec: {
                paper_id: "spec_123",
                title: "Vol-Scaled ETF Trend",
                category: "described",
                hypothesis: "Trend persists across liquid ETFs.",
                universe: ["SPY", "QQQ"],
                frequency: "1day",
                signal_rules: ["Long positive 60d momentum"],
                claimed_metrics: {},
                ambiguities: [],
                test_type: "original",
              },
              data_needs: [],
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          );
        }
        return new Response(JSON.stringify({ run_id: "r_prompt_run" }), {
          status: 202,
          headers: { "Content-Type": "application/json" },
        });
      }),
    );
    page();
    await screen.findByRole("button", { name: "Load models" });
    fireEvent.change(screen.getByLabelText("API key"), {
      target: { value: "sk-live-test-key" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Load models" }));

    let select!: HTMLSelectElement;
    await waitFor(() => {
      const el = screen.getByLabelText("LLM model");
      expect(el.tagName).toBe("SELECT");
      select = el as HTMLSelectElement;
      expect(select.value).toBe("gpt-6.1-sol");
    });
    expect(select.innerHTML).not.toContain("gpt-4o");

    fireEvent.change(screen.getByLabelText("Describe a strategy"), {
      target: { value: "Vol-scaled momentum on SPY and QQQ" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "Draft specification" }),
    );
    await screen.findByText("Vol-Scaled ETF Trend");
    fireEvent.click(
      screen.getByRole("button", { name: "▷ Run strategy in arena" }),
    );
    await screen.findByText("Opened r_prompt_run");

    const intakeCall = calls.find((c) => c.path === "/api/intake");
    const runCall = calls.find((c) => c.path === "/api/runs");
    expect(intakeCall?.headers["X-LLM-API-Key"]).toBe("sk-live-test-key");
    expect(intakeCall?.headers["X-LLM-Model"]).toBe("gpt-6.1-sol");
    expect(runCall?.headers["X-LLM-API-Key"]).toBe("sk-live-test-key");
    expect(runCall?.headers["X-LLM-Model"]).toBe("gpt-6.1-sol");
  });
});
