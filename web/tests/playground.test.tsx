import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { MemoryRouter } from "react-router-dom";
import { PlaygroundPage } from "../src/pages/Playground";

afterEach(() => vi.unstubAllGlobals());

describe("Rhai Playground (zero-key live eval runner)", () => {
  it("loads templates and evaluates a strategy without requiring an API key", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string, init?: RequestInit) => {
        if (path === "/api/playground/templates") {
          return new Response(
            JSON.stringify({
              templates: [
                {
                  id: "vol_scaled_trend",
                  name: "Vol-Scaled Multi-Asset Trend",
                  description: "Trend with rebalance band.",
                  code: 'fn metadata() { #{ frequency: "1day", universe: ["SPY"], params: #{ lb: 20 } } }',
                },
              ],
            }),
            { status: 200, headers: { "Content-Type": "application/json" } },
          );
        }
        expect(path).toBe("/api/playground/run");
        expect(init?.method).toBe("POST");
        const headers = (init?.headers ?? {}) as Record<string, string>;
        expect(headers["X-LLM-API-Key"]).toBeUndefined();
        return new Response(
          JSON.stringify({
            elapsed_ms: 28.4,
            frequency: "1day",
            universe: ["SPY"],
            extra: [],
            params: { lb: 20 },
            status: "FAILED_EVAL_4",
            evals_passed: 3,
            verified_sharpe: 0.42,
            excess_oos_sharpe: 0.21,
            break_even_bps: 7.5,
            evals: [
              { n: 1, name: "lookahead", passed: true, metrics: {} },
              { n: 2, name: "friction", passed: true, metrics: {} },
              { n: 3, name: "sensitivity", passed: true, metrics: {} },
              { n: 4, name: "decay", passed: false, metrics: {} },
              { n: 5, name: "deflated_sharpe", passed: false, metrics: {} },
            ],
            equity: {
              dates: ["2024-01-02", "2024-01-03", "2024-01-04"],
              gross: [1.0, 1.01, 1.02],
              net: [1.0, 1.009, 1.018],
              is_end: "2024-01-03",
              oos_end: "2024-01-04",
            },
            benchmark_spy: {
              symbol: "SPY",
              equity: [1.0, 1.005, 1.01],
              is_sharpe: 0.9,
              oos_sharpe: 0.85,
              total_return: 0.01,
            },
            yearly_breakdown: [
              {
                year: 2024,
                trading_days: 3,
                total_return: 0.018,
                sharpe: 1.1,
                max_drawdown: -0.005,
              },
            ],
            cost_sharpes: { IS: { "5": 0.7 }, OOS: { "5": 0.42 } },
            gross_diagnostics: null,
            limitations: [],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }),
    );

    render(
      <MemoryRouter>
        <PlaygroundPage />
      </MemoryRouter>,
    );

    await screen.findByText("Vol-Scaled Multi-Asset Trend");
    fireEvent.click(
      screen.getByRole("button", { name: "▷ Run 5 deterministic evals" }),
    );

    await screen.findByText("28.4 ms in Rust");
    expect(screen.getByText("Yearly net performance breakdown")).toBeVisible();
    expect(screen.getByText("2024")).toBeVisible();
    expect(screen.getByText(/DTB3/)).toBeVisible();
  });

  it("displays sandbox validation errors cleanly", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/playground/templates") {
          return new Response(JSON.stringify({ templates: [] }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        return new Response(
          JSON.stringify({
            detail: "Negative lag/shift is forbidden (lookahead bias)",
          }),
          { status: 422, headers: { "Content-Type": "application/json" } },
        );
      }),
    );

    render(
      <MemoryRouter>
        <PlaygroundPage />
      </MemoryRouter>,
    );

    fireEvent.change(screen.getByLabelText("Rhai strategy code"), {
      target: { value: "bad code" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "▷ Run 5 deterministic evals" }),
    );

    await screen.findByRole("alert");
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Negative lag/shift is forbidden",
    );
  });
});
