import { useEffect, useRef, useState } from "react";
import {
  Link,
  useNavigate,
  useParams,
  useSearchParams,
} from "react-router-dom";
import { api, subscribeRun } from "../api";
import {
  inferProviderFromKey,
  loadByok,
  saveByok,
  type ByokConfig,
  type LlmProvider,
} from "../byok";
import {
  auditSuffix,
  formatDate,
  formatNumber,
  isTerminal,
  laneNames,
  mergeEvents,
} from "../evidence";
import { useResource } from "../hooks";
import type {
  Event,
  IntakeReply,
  LlmModelsResponse,
  ObjectData,
  RunSummary,
} from "../types";
import { ArtifactLinks } from "../components/Artifacts";
import {
  AuditToggle,
  Chip,
  DataNeedRow,
  Empty,
  ErrorState,
  JsonBlock,
  Loading,
  LogList,
  Notes,
  PageTitle,
  SpecPanel,
  Stat,
  StatusPill,
  StepPipeline,
  Unavailable,
  VariantCard,
  VariantStatus,
  availableEvalCount,
} from "../components/common";

export function RunPage() {
  const { runId } = useParams();
  const [params, setParams] = useSearchParams();
  const audit = params.get("include_voided") === "true";
  const navigate = useNavigate();
  const history = useResource(() => api.runs(audit), `runs:${audit}`);
  if (!runId)
    return (
      <>
        <PageTitle
          title="Runs"
          aside={
            <Link className="button primary" to="/new">
              ＋ New run
            </Link>
          }
        />
        <div className="row between">
          <p className="muted">
            Retained factory runs. Reopen any run to inspect its recorded
            evidence.
          </p>
          <AuditToggle
            value={audit}
            onChange={(value) =>
              setParams(value ? { include_voided: "true" } : {})
            }
          />
        </div>
        {history.loading ? (
          <Loading />
        ) : history.error ? (
          <ErrorState
            message={history.error}
            retry={() => void history.reload()}
          />
        ) : history.data?.runs.length ? (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>Run / source</th>
                  <th>Started</th>
                  <th>Status</th>
                  <th>Variants</th>
                  <th>Time / model cost</th>
                </tr>
              </thead>
              <tbody>
                {history.data.runs.map((run) => (
                  <tr key={run.run_id}>
                    <td className="source-cell">
                      <Link to={`/runs/${run.run_id}${auditSuffix(audit)}`}>
                        {run.source?.title ??
                          run.submission?.upload_name ??
                          "Extraction did not produce a source"}
                      </Link>
                      <p className="caption">{run.run_id}</p>
                      {run.error && <p className="failed-text">{run.error}</p>}
                      <Notes
                        notes={[
                          ...new Set(run.variants.flatMap((v) => v.notes)),
                          ...(run.void_reason ? [run.void_reason] : []),
                        ]}
                      />
                    </td>
                    <td className="caption">{formatDate(run.started_at)}</td>
                    <td>
                      <StatusPill status={run.status} />
                    </td>
                    <td>
                      <div className="stack">
                        {run.variants.map((v) => (
                          <Link
                            key={v.variant_id}
                            to={`/variants/${v.variant_id}${auditSuffix(audit)}`}
                            className="row"
                          >
                            <Chip>
                              {v.variant} · {v.test_type} · {v.evals_passed}/5
                              passed
                            </Chip>
                            <StatusPill status={v.status} />
                          </Link>
                        ))}
                        {!run.variants.length && (
                          <span className="muted">None produced</span>
                        )}
                      </div>
                    </td>
                    <td className="mono">
                      {formatNumber(run.wall_seconds, 1)} s<br />
                      {run.estimated_model_cost_usd == null
                        ? "—"
                        : `$${formatNumber(run.estimated_model_cost_usd, 4)}`}
                      <p className="caption">
                        {run.cost_complete === false
                          ? "Incomplete cost estimate"
                          : run.cost_complete === true
                            ? "Estimated model cost"
                            : "Cost completeness unknown"}
                      </p>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <Empty>No recorded runs yet. Upload a paper to start.</Empty>
        )}
      </>
    );
  return (
    <RunDetailPage
      key={`${runId}:${audit}`}
      runId={runId}
      audit={audit}
      onAudit={(value) => setParams(value ? { include_voided: "true" } : {})}
      selectRun={(id) => navigate(`/runs/${id}${auditSuffix(audit)}`)}
      runs={history.data?.runs ?? []}
    />
  );
}

function RunDetailPage({
  runId,
  audit,
  onAudit,
  selectRun,
  runs,
}: {
  runId: string;
  audit: boolean;
  onAudit: (v: boolean) => void;
  selectRun: (id: string) => void;
  runs: Pick<RunSummary, "run_id" | "source" | "submission">[];
}) {
  const resource = useResource(
    () => api.run(runId, audit),
    `${runId}:${audit}`,
  );
  const [events, setEvents] = useState<Event[]>([]);
  const [eventError, setEventError] = useState<string | null>(null);
  const [streamState, setStreamState] = useState("Loading event history…");
  const [lane, setLane] = useState("overview");
  const [selectedStep, setSelectedStep] = useState<string | null>(null);
  const cursor = useRef(0);
  const refresh = useRef<ReturnType<typeof setTimeout> | null>(null);
  const run = resource.data;
  const active = run ? !isTerminal(run.status) : false;
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        let after = 0;
        for (;;) {
          const page = await api.events(runId, audit, after);
          if (cancelled) return;
          setEvents((previous) => mergeEvents(previous, page.events));
          if (page.events.length)
            cursor.current = Math.max(
              cursor.current,
              ...page.events.map((e) => e.seq),
            );
          if (page.events.length < 1000 || page.next_seq <= after) break;
          after = page.next_seq;
        }
        setStreamState("Recorded event history");
      } catch (e) {
        if (!cancelled)
          setEventError(
            e instanceof Error ? e.message : "Event history unavailable",
          );
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [runId, audit]);
  useEffect(() => {
    if (!active) return;
    const close = subscribeRun(
      runId,
      audit,
      cursor.current,
      (event) => {
        cursor.current = Math.max(cursor.current, event.seq);
        setEvents((previous) => mergeEvents(previous, [event]));
        if (refresh.current) clearTimeout(refresh.current);
        refresh.current = setTimeout(
          () => void resource.reload(true),
          event.stage === "done" ? 0 : 350,
        );
        if (event.stage === "done")
          void api
            .events(runId, audit, event.seq)
            .then((tail) =>
              setEvents((previous) => mergeEvents(previous, tail.events)),
            )
            .catch(() =>
              setEventError(
                "The final event tail could not be read. Reload to retry.",
              ),
            );
      },
      setStreamState,
    );
    const interval = setInterval(() => void resource.reload(true), 12000);
    return () => {
      close();
      clearInterval(interval);
      if (refresh.current) clearTimeout(refresh.current);
    };
  }, [runId, audit, active, resource.reload]);
  if (resource.loading && !run) return <Loading label="Loading run…" />;
  if (!run)
    return (
      <ErrorState
        message={resource.error ?? "Run not found."}
        retry={() => void resource.reload()}
      />
    );
  const selected = run.variants.find((v) => v.variant === lane);
  const sourceArtifacts = run.artifacts.filter(
    (a) =>
      a.source_id === run.source?.source_id &&
      ["paper_pdf", "paper_text", "source_spec"].includes(a.kind),
  );
  return (
    <>
      <PageTitle
        title={`Run ${run.run_id}`}
        aside={<StatusPill status={run.status} />}
      >
        <span className="caption">
          {run.source?.title ??
            run.submission?.upload_name ??
            "No source extracted"}
        </span>
      </PageTitle>
      <div className="row between">
        <div className="row">
          <Link className="caption" to={`/runs${auditSuffix(audit)}`}>
            ← Run history
          </Link>
          <label className="caption run-selector">
            Open run
            <select
              aria-label="Open run"
              value={runId}
              onChange={(e) => selectRun(e.target.value)}
            >
              {/* The current detail keeps changing during extraction; history
                  may still contain the original source-less reservation. */}
              {[run, ...runs.filter((r) => r.run_id !== runId)].map((r) => (
                <option key={r.run_id} value={r.run_id}>
                  {r.run_id} ·{" "}
                  {r.source?.title ??
                    r.submission?.upload_name ??
                    "No extracted source"}
                </option>
              ))}
            </select>
          </label>
        </div>
        <AuditToggle value={audit} onChange={onAudit} />
      </div>
      {resource.error && (
        <ErrorState
          message={resource.error}
          retry={() => void resource.reload()}
        />
      )}
      <Notes
        notes={[
          ...(run.void_reason ? [run.void_reason] : []),
          ...(run.error
            ? [`${run.error_type ?? "Run failure"}: ${run.error}`]
            : []),
        ]}
      />
      <div className="run-layout">
        <aside className="stack">
          <SpecPanel source={run.source}>
            <ArtifactLinks artifacts={sourceArtifacts} audit={audit} />
          </SpecPanel>
          <section className="card">
            <span className="eyebrow">Data needs</span>
            {run.data_needs.length ? (
              run.data_needs.map((need) => (
                <DataNeedRow key={need.id} need={need} />
              ))
            ) : (
              <p className="muted">No data needs were recorded.</p>
            )}
          </section>
        </aside>
        <div className="stack">
          <div className="run-tabs" role="tablist" aria-label="Variant lanes">
            <button
              role="tab"
              aria-selected={lane === "overview"}
              onClick={() => setLane("overview")}
            >
              <strong>Overview</strong>
              <span className="caption">All recorded variants</span>
              <span className="mono">
                {run.variants.length} variants ·{" "}
                {run.variants.filter((v) => v.status === "VERIFIED").length}{" "}
                verified
              </span>
            </button>
            {["A", "B", "C"].map((letter) => {
              const v = run.variants.find((v) => v.variant === letter);
              return (
                <button
                  key={letter}
                  role="tab"
                  aria-selected={lane === letter}
                  onClick={() => {
                    setSelectedStep(null);
                    setLane(letter);
                  }}
                >
                  <strong>
                    {letter}　{laneNames[letter]}
                  </strong>
                  {v ? (
                    <>
                      <span className="caption">
                        {v.test_type} · {v.evals_passed}/5 passed
                      </span>
                      <span className="caption">
                        {availableEvalCount(v.steps)}/5 results available
                      </span>
                      <VariantStatus variant={v} parentStatus={run.status} />
                    </>
                  ) : (
                    <span className="caption">
                      {active ? "Not produced yet" : "Not produced"}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
          {lane === "overview" ? (
            <>
              {run.variants.map((v) => (
                <VariantCard
                  key={v.variant_id}
                  variant={v}
                  parentStatus={run.status}
                  audit={audit}
                  onSelect={() => {
                    setSelectedStep(null);
                    setLane(v.variant);
                  }}
                  onSelectStep={(id) => {
                    setSelectedStep(id);
                    setLane(v.variant);
                  }}
                />
              ))}
              {!run.variants.length && (
                <section className="card">
                  <h2>
                    {active
                      ? "The factory is working"
                      : "No variants were produced"}
                  </h2>
                  <p>
                    {active
                      ? "Extraction and data checks appear below as they are recorded."
                      : "The retained errors and events below explain where the run stopped."}
                  </p>
                </section>
              )}
              <p className="caption">
                Results appear as each check finishes. Recovered outcomes
                identify their stored evidence; missing results remain
                unpublished. Click an evaluation to inspect its details and
                logs.
              </p>
              {run.steps.length > 0 && (
                <section className="card">
                  <h2>Shared pipeline</h2>
                  <StepPipeline steps={run.steps} />
                </section>
              )}
            </>
          ) : selected ? (
            <>
              <VariantCard
                variant={selected}
                onSelectStep={setSelectedStep}
                parentStatus={run.status}
                audit={audit}
              />
              <section className="card">
                <h2>{laneNames[selected.variant]} · steps &amp; repairs</h2>
                <p className="muted">
                  Bug-only repairs are bounded to three attempts. Performance
                  failures are final.
                </p>
                <StepPipeline
                  steps={selected.steps}
                  selectedId={selectedStep}
                  onSelect={setSelectedStep}
                />
              </section>
            </>
          ) : (
            <Empty>This variant has not been produced.</Empty>
          )}
          <div className="stats">
            <Stat
              label="Wall time"
              value={
                run.wall_seconds == null
                  ? "—"
                  : `${formatNumber(run.wall_seconds, 1)} s`
              }
            />
            <Stat
              label="Model cost"
              value={
                run.estimated_model_cost_usd == null
                  ? "—"
                  : `$${formatNumber(run.estimated_model_cost_usd, 4)}`
              }
              detail={
                run.cost_complete === false
                  ? "Incomplete estimate"
                  : run.cost_complete === true
                    ? "Complete estimate"
                    : "Not recorded"
              }
            />
            <Stat
              label="Started"
              value={<span className="mono">{formatDate(run.started_at)}</span>}
            />
            <Stat
              label="Created"
              value={<span className="mono">{formatDate(run.created_at)}</span>}
            />
          </div>
          <section className="card">
            <div className="row between">
              <h2>Event log</h2>
              <span className="caption">
                {active ? streamState : "Recorded history · run terminated"}
              </span>
            </div>
            {eventError && <ErrorState message={eventError} />}
            {events.length > 0 && (
              <p className="notice">
                <span className="eyebrow">
                  Latest event · #{events.at(-1)!.seq}
                </span>
                <br />
                {events.at(-1)!.message}
              </p>
            )}
            <div
              className="log-scroll"
              tabIndex={0}
              aria-label="Recorded run events"
            >
              <LogList
                events={
                  lane === "overview"
                    ? events
                    : events.filter(
                        (e) => e.variant === lane || e.variant == null,
                      )
                }
              />
            </div>
          </section>
          {run.extraction_diagnostics.length > 0 && (
            <section className="card">
              <h2>Extraction diagnostics</h2>
              <JsonBlock value={run.extraction_diagnostics} />
            </section>
          )}
          <section className="card">
            <h2>Retained evidence</h2>
            <ArtifactLinks artifacts={run.artifacts} audit={audit} />
            {!run.artifacts.length && (
              <Empty>No related artifacts recorded.</Empty>
            )}
            <details>
              <summary>Model usage ({run.usage.length} records)</summary>
              <JsonBlock value={run.usage} />
            </details>
          </section>
        </div>
      </div>
    </>
  );
}

const STARTER_PROMPTS = [
  {
    label: "Vol-scaled ETF trend",
    prompt:
      "Daily volatility-scaled momentum across SPY, QQQ, TLT, and GLD. Go long assets with positive 60-day return and short negative ones, weighted inversely by 20-day volatility.",
  },
  {
    label: "Tech RSI mean reversion",
    prompt:
      "Daily mean-reversion strategy on AAPL, MSFT, NVDA, AMZN, GOOGL, META. Buy oversold stocks when 14-day RSI drops below 30 and exit or short when RSI exceeds 70, equal-weighted.",
  },
  {
    label: "Intraday SPY/QQQ EMA cross",
    prompt:
      "1-minute intraday trend-following on SPY and QQQ using a fast 15-minute EMA crossing a slow 60-minute EMA, flattening exposure near the session close.",
  },
];

export function NewRunPage() {
  const [file, setFile] = useState<File | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [dragging, setDragging] = useState(false);

  // BYOK state (sessionStorage only; never persisted server-side)
  const [byok, setByok] = useState<ByokConfig>(() => loadByok());
  const [showKey, setShowKey] = useState(false);
  const [modelsInfo, setModelsInfo] = useState<LlmModelsResponse | null>(null);
  const [modelsLoading, setModelsLoading] = useState(false);
  const [modelsError, setModelsError] = useState<string | null>(null);
  const modelsReqSeq = useRef(0);

  // English Intake state (prompt -> StrategySpec -> live backtest)
  const [prompt, setPrompt] = useState("");
  const [sessionId, setSessionId] = useState<string | undefined>(undefined);
  const [chat, setChat] = useState<{ role: "user" | "assistant"; text: string }[]>(
    [],
  );
  const [intakeReply, setIntakeReply] = useState<IntakeReply | null>(null);
  const [intakeBusy, setIntakeBusy] = useState(false);
  const [intakeError, setIntakeError] = useState<string | null>(null);
  const [specBusy, setSpecBusy] = useState(false);

  const navigate = useNavigate();

  function updateByok(patch: Partial<ByokConfig>) {
    const next: ByokConfig = { ...byok, ...patch };
    if (patch.apiKey !== undefined) {
      const inferred = inferProviderFromKey(patch.apiKey);
      if (inferred) {
        next.provider = inferred;
      }
    }
    if (patch.provider && patch.provider !== byok.provider) {
      next.model = "";
    }
    setByok(next);
    saveByok(next);
  }

  async function refreshModels(target: ByokConfig = byok) {
    const seq = ++modelsReqSeq.current;
    setModelsLoading(true);
    setModelsError(null);
    try {
      const apiKey = target.apiKey.trim();
      const data = await api.llmModels(
        apiKey ? { provider: target.provider, apiKey } : undefined,
      );
      if (seq !== modelsReqSeq.current) return;
      setModelsInfo(data);
      const next: ByokConfig = { ...target };
      const available = apiKey
        ? data.models.filter((m) => m.provider === next.provider)
        : data.models;
      if (data.default_provider === "anthropic" || data.default_provider === "openai") {
        if (!apiKey && !next.model.trim()) {
          next.provider = data.default_provider;
        }
      }
      if (apiKey) {
        if (!next.model.trim() || !available.some((m) => m.id === next.model)) {
          next.model = available[0]?.id ?? "";
        }
      } else if (next.model.trim()) {
        const matched = data.models.find((m) => m.id === next.model);
        if (!matched) {
          next.model = "";
        } else if (
          matched.provider === "anthropic" ||
          matched.provider === "openai"
        ) {
          next.provider = matched.provider;
        }
      }
      setByok(next);
      saveByok(next);
    } catch (e) {
      if (seq !== modelsReqSeq.current) return;
      setModelsError(
        e instanceof Error
          ? e.message
          : "Could not load models from the API key.",
      );
    } finally {
      if (seq === modelsReqSeq.current) {
        setModelsLoading(false);
      }
    }
  }

  useEffect(() => {
    void refreshModels(byok);
    // Load models for the initial session/server key once on mount.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const visibleModels = (modelsInfo?.models ?? []).filter((m) =>
    byok.apiKey.trim() ? m.provider === byok.provider : true,
  );
  const envDefaultSummary = (() => {
    const roles = modelsInfo?.configured_roles ?? {};
    const unique = [...new Set(Object.values(roles))];
    if (unique.length > 0) return unique.join(" / ");
    return modelsInfo?.default_model ?? "";
  })();
  const modelChipLabel = (() => {
    const hasKey = Boolean(byok.apiKey.trim());
    if (hasKey) {
      return byok.model.trim()
        ? `${byok.provider} · ${byok.model}`
        : `${byok.provider} · select model`;
    }
    if (byok.model.trim()) {
      return `${byok.provider} · ${byok.model} (override)`;
    }
    if (envDefaultSummary) {
      return `server .env · ${envDefaultSummary}`;
    }
    if (modelsInfo?.source === "byok_required") {
      return "BYOK key required";
    }
    return modelsLoading ? "Loading models…" : "Server .env default";
  })();

  function selectFile(candidate: File | undefined) {
    setError(null);
    if (!candidate) return;
    if (!candidate.name.toLowerCase().endsWith(".pdf")) {
      setError("Choose a PDF file.");
      setFile(null);
      return;
    }
    if (candidate.size > 30_000_000) {
      setError("The PDF must be 30 MB or smaller.");
      setFile(null);
      return;
    }
    setFile(candidate);
  }

  async function submit() {
    if (!file || busy) return;
    setBusy(true);
    setError(null);
    try {
      const result = await api.startRun(file);
      navigate(`/runs/${result.run_id}`);
    } catch (e) {
      setError(
        e instanceof Error ? e.message : "The run could not be started.",
      );
      setBusy(false);
    }
  }

  async function sendIntake(overrideMessage?: string) {
    const message = (overrideMessage ?? prompt).trim();
    if (!message || intakeBusy) return;
    setIntakeBusy(true);
    setIntakeError(null);
    setChat((prev) => [...prev, { role: "user", text: message }]);
    setPrompt("");
    try {
      const reply = await api.intake(message, sessionId);
      setSessionId(reply.session_id);
      setIntakeReply(reply);
      setChat((prev) => [...prev, { role: "assistant", text: reply.reply }]);
    } catch (e) {
      setIntakeError(
        e instanceof Error ? e.message : "Could not draft strategy spec.",
      );
    } finally {
      setIntakeBusy(false);
    }
  }

  async function launchSpecRun() {
    if (!intakeReply?.spec_id || !intakeReply.spec || specBusy) return;
    setSpecBusy(true);
    setIntakeError(null);
    try {
      const result = await api.startSpecRun(
        intakeReply.spec_id,
        intakeReply.spec as unknown as ObjectData,
      );
      navigate(`/runs/${result.run_id}`);
    } catch (e) {
      setIntakeError(
        e instanceof Error ? e.message : "Could not launch arena run.",
      );
      setSpecBusy(false);
    }
  }

  return (
    <>
      <PageTitle title="New run" />
      <div className="flow-strip" aria-label="Factory flow">
        <div className={intakeReply?.spec ? "" : "current"}>
          <span className="mono">01</span> Idea
        </div>
        <div className={intakeReply?.spec ? "current" : ""}>
          <span className="mono">02</span> Spec
        </div>
        <div>
          <span className="mono">03</span> Data check
        </div>
        <div>
          <span className="mono">04</span> Three workers
        </div>
        <div>
          <span className="mono">05</span> Deterministic evals
        </div>
      </div>

      <section className="card" style={{ marginBottom: "1rem" }}>
        <div className="row between">
          <h2>Model key (BYOK)</h2>
          <Chip>{modelChipLabel}</Chip>
        </div>
        <div className="row" style={{ gap: "0.75rem", flexWrap: "wrap", alignItems: "flex-end" }}>
          <label className="stack" style={{ gap: "0.25rem" }}>
            <span className="caption">Provider</span>
            <select
              aria-label="LLM provider"
              value={byok.provider}
              onChange={(e) => {
                const provider = e.target.value as LlmProvider;
                const next: ByokConfig = { ...byok, provider, model: "" };
                setByok(next);
                saveByok(next);
                if (next.apiKey.trim()) void refreshModels(next);
              }}
            >
              <option value="openai">OpenAI</option>
              <option value="anthropic">Anthropic</option>
            </select>
          </label>
          <label className="stack" style={{ gap: "0.25rem", minWidth: "260px" }}>
            <span className="caption">
              Model {modelsLoading ? "(loading…)" : "(from active key)"}
            </span>
            {visibleModels.length > 0 ? (
              <select
                aria-label="LLM model"
                value={byok.model}
                onChange={(e) => {
                  const value = e.target.value;
                  const chosen = visibleModels.find((m) => m.id === value);
                  const next: ByokConfig = {
                    ...byok,
                    model: value,
                    ...(chosen &&
                    (chosen.provider === "openai" ||
                      chosen.provider === "anthropic")
                      ? { provider: chosen.provider }
                      : {}),
                  };
                  setByok(next);
                  saveByok(next);
                }}
              >
                {!byok.apiKey.trim() && modelsInfo?.source === "server_env" && (
                  <option value="">
                    Server .env defaults
                    {envDefaultSummary ? ` (${envDefaultSummary})` : ""}
                  </option>
                )}
                {visibleModels.map((m) => (
                  <option key={`${m.provider}:${m.id}`} value={m.id}>
                    {!byok.apiKey.trim() &&
                    (modelsInfo?.providers.length ?? 0) > 1
                      ? `${m.provider}:${m.label}`
                      : m.label}
                  </option>
                ))}
              </select>
            ) : (
              <input
                aria-label="LLM model"
                type="text"
                value={byok.model}
                placeholder="Enter key and click Load models"
                onChange={(e) => updateByok({ model: e.target.value })}
              />
            )}
          </label>
          <label className="stack" style={{ gap: "0.25rem", flex: 1, minWidth: "240px" }}>
            <span className="caption">API key (kept in browser session only)</span>
            <div className="row" style={{ gap: "0.5rem" }}>
              <input
                aria-label="API key"
                type={showKey ? "text" : "password"}
                value={byok.apiKey}
                placeholder={
                  byok.provider === "anthropic" ? "sk-ant-..." : "sk-..."
                }
                onChange={(e) => updateByok({ apiKey: e.target.value })}
                style={{ flex: 1 }}
              />
              <button
                type="button"
                disabled={modelsLoading}
                onClick={() => void refreshModels(byok)}
              >
                {modelsLoading ? "Loading…" : "Load models"}
              </button>
              <button
                type="button"
                onClick={() => setShowKey((prev) => !prev)}
              >
                {showKey ? "Hide" : "Show"}
              </button>
              {(byok.apiKey || byok.model) && (
                <button
                  type="button"
                  onClick={() => {
                    const cleared: ByokConfig = {
                      ...byok,
                      apiKey: "",
                      model: "",
                    };
                    setByok(cleared);
                    saveByok(cleared);
                    void refreshModels(cleared);
                  }}
                >
                  Clear
                </button>
              )}
            </div>
          </label>
        </div>
        {modelsError && (
          <div style={{ marginTop: "0.5rem" }}>
            <ErrorState message={modelsError} />
          </div>
        )}
        {modelsInfo?.warnings && modelsInfo.warnings.length > 0 && (
          <p className="caption failed-text" style={{ marginTop: "0.5rem" }}>
            {modelsInfo.warnings.join(" · ")}
          </p>
        )}
        <p className="caption" style={{ marginTop: "0.5rem" }}>
          Browsing runs, leaderboard, graveyard, and evals is always free. Models
          are fetched live from your active key via <code>/api/llm/models</code>.
          Your key stays in <code>sessionStorage</code>, is sent per request via
          HTTP headers, and is never logged or saved on the server.
        </p>
      </section>

      <div className="two-col">
        <section className="card">
          <div className="row between">
            <h2>Describe a strategy</h2>
            <Chip>Prompt → Backtest</Chip>
          </div>
          <p className="muted">
            Describe a trading idea in plain English. The Intake Architect turns
            it into a testable specification, then three workers implement it in
            sandboxed Rhai and the Rust harness runs all five deterministic
            evals.
          </p>
          <div className="row" style={{ gap: "0.4rem", flexWrap: "wrap" }}>
            {STARTER_PROMPTS.map((item) => (
              <button
                key={item.label}
                type="button"
                className="caption"
                disabled={intakeBusy}
                onClick={() => setPrompt(item.prompt)}
              >
                {item.label}
              </button>
            ))}
          </div>
          {chat.length > 0 && (
            <div className="stack" style={{ gap: "0.5rem", marginTop: "0.5rem" }}>
              {chat.map((turn, idx) => (
                <div key={idx} className="notice">
                  <span className="eyebrow">
                    {turn.role === "user" ? "You" : "Intake Architect"}
                  </span>
                  <p>{turn.text}</p>
                </div>
              ))}
            </div>
          )}
          {intakeReply?.questions && intakeReply.questions.length > 0 && (
            <div className="spec-field">
              <span className="eyebrow">Follow-up questions</span>
              <ul>
                {intakeReply.questions.map((q) => (
                  <li key={q}>{q}</li>
                ))}
              </ul>
            </div>
          )}
          <textarea
            aria-label="Describe a strategy"
            rows={4}
            value={prompt}
            disabled={intakeBusy}
            onChange={(e) => setPrompt(e.target.value)}
            placeholder="e.g. Daily vol-scaled 60-day momentum across SPY, QQQ, TLT, and GLD..."
          />
          {intakeError && <ErrorState message={intakeError} />}
          <div className="row" style={{ gap: "0.5rem" }}>
            <button
              type="button"
              className="primary"
              disabled={!prompt.trim() || intakeBusy}
              onClick={() => void sendIntake()}
            >
              {intakeBusy
                ? "Drafting specification…"
                : chat.length
                  ? "Reply & refine spec"
                  : "Draft specification"}
            </button>
            {chat.length > 0 && (
              <button
                type="button"
                disabled={intakeBusy}
                onClick={() => {
                  setSessionId(undefined);
                  setChat([]);
                  setIntakeReply(null);
                  setIntakeError(null);
                }}
              >
                Reset
              </button>
            )}
          </div>
        </section>

        <section className="card">
          <div className="row between">
            <h2>Review spec</h2>
            <Chip>
              {intakeReply?.ready ? "Ready for arena" : "Awaiting draft"}
            </Chip>
          </div>
          {intakeReply?.spec ? (
            <>
              <h3>{intakeReply.spec.title}</h3>
              <div className="inline-meta">
                <Chip>{intakeReply.spec.test_type}</Chip>
                <Chip>{intakeReply.spec.frequency} tier</Chip>
              </div>
              <div className="symbol-list">
                {intakeReply.spec.universe.map((sym) => (
                  <Chip key={sym}>{sym}</Chip>
                ))}
              </div>
              <div className="spec-field">
                <span className="eyebrow">Hypothesis</span>
                <p>{intakeReply.spec.hypothesis}</p>
              </div>
              <div className="spec-field">
                <span className="eyebrow">Rules</span>
                <ul>
                  {intakeReply.spec.signal_rules.map((r) => (
                    <li key={r}>{r}</li>
                  ))}
                </ul>
              </div>
              {intakeReply.spec.parameters &&
                Object.keys(intakeReply.spec.parameters).length > 0 && (
                  <div className="spec-field">
                    <span className="eyebrow">Parameters</span>
                    <JsonBlock value={intakeReply.spec.parameters} />
                  </div>
                )}
              {intakeReply.data_needs.length > 0 && (
                <div className="stack">
                  {intakeReply.data_needs.map((need) => (
                    <DataNeedRow key={need.id} need={need} />
                  ))}
                </div>
              )}
              <button
                type="button"
                className="primary"
                disabled={!intakeReply.ready || specBusy}
                onClick={() => void launchSpecRun()}
              >
                {specBusy
                  ? "Launching arena run…"
                  : "▷ Run strategy in arena"}
              </button>
            </>
          ) : (
            <p className="muted">
              Draft a strategy on the left to inspect its extracted universe,
              rules, and parameters before running the three workers and five
              deterministic evals.
            </p>
          )}
        </section>

        <section className="card">
          <div className="row between">
            <h2>Upload a paper</h2>
            <Chip>Paper</Chip>
          </div>
          <div
            className={`upload-zone ${dragging ? "dragging" : ""}`}
            onDragOver={(event) => {
              event.preventDefault();
              if (!busy) setDragging(true);
            }}
            onDragLeave={() => setDragging(false)}
            onDrop={(event) => {
              event.preventDefault();
              setDragging(false);
              if (!busy) selectFile(event.dataTransfer.files[0]);
            }}
          >
            <span aria-hidden="true">↥</span>
            <strong>Drag a PDF here</strong>
            <label className="screen-reader-only" htmlFor="paper-upload">
              Choose paper PDF
            </label>
            <input
              id="paper-upload"
              className="file-input"
              type="file"
              accept="application/pdf,.pdf"
              disabled={busy}
              onChange={(event) => selectFile(event.target.files?.[0])}
            />
            <span className="caption">Text-based PDF · up to 30 MB</span>
          </div>
          {file && (
            <div className="notice">
              <strong>{file.name}</strong>
              <p className="caption">
                {(file.size / 1_000_000).toFixed(2)} MB selected
              </p>
            </div>
          )}
          {error && <ErrorState message={error} />}
          <p className="muted">
            The extractor reads your paper into a strategy spec. Three workers
            implement it in sandboxed Rhai, and the deterministic Rust harness
            judges every variant.
          </p>
          <button
            className="primary"
            disabled={!file || busy}
            onClick={() => void submit()}
          >
            {busy ? "Starting real run…" : "▷ Test in arena"}
          </button>
        </section>

        <section className="card">
          <h2>Data coverage</h2>
          <p className="muted">
            Available market data includes 10 years of daily S&amp;P 500 + ETF
            bars and 3 years of 1-minute intraday bars for 50 liquid stocks &amp;
            ETFs. HOLDOUT splits remain strictly sealed.
          </p>
          <Link className="button" to="/data">
            Inspect data catalog →
          </Link>
        </section>
      </div>
    </>
  );
}
