import { useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
import { api } from "../api";
import { EquityChart } from "../components/Charts";
import { GrossDiagnosticsPanel } from "../components/GrossDiagnostics";
import {
  Chip,
  ErrorState,
  JsonBlock,
  PageTitle,
  Stat,
  StatusPill,
} from "../components/common";
import { formatNumber } from "../evidence";
import type { PlaygroundResult, PlaygroundTemplate } from "../types";

export function PlaygroundPage() {
  const location = useLocation();
  const initialState = (location.state as { code?: string } | null) ?? null;

  const [templates, setTemplates] = useState<PlaygroundTemplate[]>([]);
  const [selectedId, setSelectedId] = useState<string>("");
  const [code, setCode] = useState<string>(initialState?.code ?? "");
  const [result, setResult] = useState<PlaygroundResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    void api
      .playgroundTemplates()
      .then((res) => {
        if (!active) return;
        setTemplates(res.templates);
        if (!initialState?.code && res.templates.length > 0) {
          setSelectedId(res.templates[0].id);
          setCode(res.templates[0].code);
        }
      })
      .catch(() => {
        /* Templates are optional convenience presets. */
      });
    return () => {
      active = false;
    };
  }, [initialState?.code]);

  async function runCode() {
    if (!code.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      const res = await api.playgroundRun(code);
      setResult(res);
    } catch (e) {
      setError(
        e instanceof Error ? e.message : "Strategy evaluation failed.",
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <PageTitle
        title="Rhai Playground"
        aside={
          <div className="row">
            <Chip>Zero API key needed</Chip>
            <Chip>Sandboxed Rust VM</Chip>
          </div>
        }
      />
      <p className="muted">
        Edit any strategy in the sandboxed Rhai DSL and run all five
        deterministic evaluations (Lookahead, Friction, Sensitivity, Decay,
        Deflated Sharpe) plus 0-bps gross diagnostics directly on real IS/OOS
        Parquet data—no LLM API key required. Ephemeral playground runs do not
        pollute the persistent leaderboard or Eval 5 trial count.
      </p>

      {templates.length > 0 && (
        <section className="card" style={{ marginBottom: "1rem" }}>
          <div className="row between">
            <h2>Starter templates</h2>
            <span className="caption">Click to load into editor</span>
          </div>
          <div
            className="row"
            style={{ gap: "0.5rem", flexWrap: "wrap", marginTop: "0.5rem" }}
          >
            {templates.map((tpl) => (
              <button
                key={tpl.id}
                type="button"
                className={selectedId === tpl.id ? "primary" : ""}
                onClick={() => {
                  setSelectedId(tpl.id);
                  setCode(tpl.code);
                  setError(null);
                }}
                title={tpl.description}
              >
                {tpl.name}
              </button>
            ))}
          </div>
          {templates.find((t) => t.id === selectedId) && (
            <p className="caption" style={{ marginTop: "0.5rem" }}>
              {templates.find((t) => t.id === selectedId)?.description}
            </p>
          )}
        </section>
      )}

      <section className="card" style={{ marginBottom: "1rem" }}>
        <div className="row between">
          <h2>Strategy code (Rhai)</h2>
          <button
            type="button"
            className="primary"
            disabled={!code.trim() || busy}
            onClick={() => void runCode()}
          >
            {busy ? "Running 5 evals…" : "▷ Run 5 deterministic evals"}
          </button>
        </div>
        <textarea
          aria-label="Rhai strategy code"
          className="mono"
          rows={18}
          value={code}
          onChange={(e) => setCode(e.target.value)}
          spellCheck={false}
          style={{ width: "100%", fontSize: "0.85rem", lineHeight: 1.45 }}
        />
        {error && <ErrorState message={error} />}
      </section>

      {result && (
        <div className="stack" style={{ gap: "1rem" }}>
          <section className="card">
            <div className="row between">
              <h2>Deterministic Verdict</h2>
              <div className="row">
                <Chip>{result.elapsed_ms.toFixed(1)} ms in Rust</Chip>
                <Chip>{result.evals_passed}/5 evals</Chip>
                <StatusPill status={result.status} />
              </div>
            </div>
            <div className="stats" style={{ marginTop: "0.75rem" }}>
              <Stat
                label="OOS Sharpe (5 bps)"
                value={formatNumber(result.verified_sharpe)}
                detail="authoritative net"
                verified={result.status === "VERIFIED"}
              />
              <Stat
                label="Break-even cost"
                value={
                  result.break_even_bps == null
                    ? "—"
                    : `${formatNumber(result.break_even_bps, 1)} bps`
                }
                detail="round trip"
              />
              <Stat
                label="SPY Control OOS"
                value={formatNumber(result.benchmark_spy?.oos_sharpe ?? null)}
                detail="buy & hold benchmark"
              />
              <Stat
                label="Runtime"
                value={`${result.elapsed_ms.toFixed(1)} ms`}
                detail={`${result.universe.length} symbols · ${result.frequency}`}
              />
            </div>
          </section>

          <section className="card">
            <h2>Equity vs SPY Control</h2>
            <EquityChart
              equity={result.equity}
              benchmark={result.benchmark_spy}
              title="Playground · Equity"
            />
            {result.excess_oos_sharpe != null && (
              <p className="caption">
                Diagnostic excess OOS Sharpe over FRED 3M T-bill (DTB3):{" "}
                {formatNumber(result.excess_oos_sharpe)}
              </p>
            )}
          </section>

          <section className="card">
            <h2>Five deterministic evals</h2>
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Eval</th>
                    <th>Verdict</th>
                    <th>Metrics</th>
                  </tr>
                </thead>
                <tbody>
                  {result.evals.map((ev) => (
                    <tr key={ev.n}>
                      <td>
                        <strong>
                          {ev.n} · {ev.name}
                        </strong>
                      </td>
                      <td
                        className={
                          !ev.passed
                            ? "failed-text"
                            : result.status === "VERIFIED"
                              ? "verified-text"
                              : ""
                        }
                      >
                        {ev.passed ? "✓ pass" : "× failed"}
                      </td>
                      <td>
                        <details>
                          <summary>Inspect metrics</summary>
                          <JsonBlock value={ev.metrics} />
                        </details>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>

          {result.yearly_breakdown.length > 0 && (
            <section className="card">
              <h2>Yearly net performance breakdown</h2>
              <div className="table-wrap">
                <table>
                  <thead>
                    <tr>
                      <th>Year</th>
                      <th>Days</th>
                      <th>Net return</th>
                      <th>Sharpe</th>
                      <th>Max drawdown</th>
                    </tr>
                  </thead>
                  <tbody>
                    {result.yearly_breakdown.map((row) => (
                      <tr key={row.year}>
                        <td className="mono">{row.year}</td>
                        <td className="mono">{row.trading_days}</td>
                        <td
                          className={`mono ${row.total_return < 0 ? "failed-text" : ""}`}
                        >
                          {(row.total_return * 100).toFixed(2)}%
                        </td>
                        <td className="mono">{formatNumber(row.sharpe)}</td>
                        <td className="mono">
                          {(row.max_drawdown * 100).toFixed(2)}%
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </section>
          )}

          {result.gross_diagnostics && (
            <section className="card">
              <h2>Gross diagnostics (0 bps)</h2>
              <GrossDiagnosticsPanel
                diagnostic={result.gross_diagnostics}
                status={result.status}
              />
            </section>
          )}
        </div>
      )}
    </>
  );
}
