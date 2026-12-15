import { useCallback, useEffect, useState } from "react";
import {
  AlertCircle,
  BarChart3,
  CheckCircle2,
  Play,
  RefreshCw,
  Scissors,
  Sparkles,
  X,
} from "lucide-react";
import type { EstadoTransport } from "../transport/types";
import type {
  InsightRecommendationItem,
  InsightReport,
} from "../types/estado";
import { formatRelativeTime } from "../lib/workflow";

interface InsightsViewProps {
  transport: EstadoTransport;
  projectId: string;
}

function kindBadgeStyle(kind: InsightRecommendationItem["kind"]): string {
  switch (kind) {
    case "prune":
      return "border-rose-500/35 bg-rose-500/10 text-rose-300";
    case "harness_tweak":
      return "border-purple-500/35 bg-purple-500/10 text-purple-300";
    case "decision":
      return "border-indigo-500/35 bg-indigo-500/10 text-indigo-300";
    case "task":
    default:
      return "border-sky-500/35 bg-sky-500/10 text-sky-300";
  }
}

function kindLabel(kind: InsightRecommendationItem["kind"]): string {
  switch (kind) {
    case "prune":
      return "prune";
    case "harness_tweak":
      return "harness tweak";
    case "decision":
      return "decision";
    case "task":
    default:
      return "task";
  }
}

function promoteButtonLabel(rec: InsightRecommendationItem): string {
  if (rec.kind === "prune") {
    return rec.target_entity_id ? "Cancel task" : "Spawn prune task";
  }
  if (rec.kind === "task") return "Create task";
  if (rec.kind === "decision") return "Create decision";
  return "Propose tweak";
}

function effectiveRecStatus(
  rec: InsightRecommendationItem,
): "open" | "promoted" | "dismissed" {
  if (
    rec.status === "open" ||
    rec.status === "promoted" ||
    rec.status === "dismissed"
  ) {
    return rec.status;
  }
  return rec.promoted ? "promoted" : "open";
}

function formatErrorMessage(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  return "Action failed. Please try again.";
}

/**
 * Conditional Analyst Insights View (78.8 / 89).
 * Strictly unreachable / hidden from top nav when `insights_count === 0`.
 */
export function InsightsView({ transport, projectId }: InsightsViewProps) {
  const [reports, setReports] = useState<InsightReport[]>([]);
  const [loading, setLoading] = useState(true);
  const [running, setRunning] = useState(false);
  const [busyRecId, setBusyRecId] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const loadReports = useCallback(async () => {
    const list = await (transport.listInsights?.(projectId) ??
      Promise.resolve([]));
    setReports(list);
  }, [transport, projectId]);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setErrorMsg(null);
    (transport.listInsights?.(projectId) ?? Promise.resolve([]))
      .then((list) => {
        if (active) setReports(list);
      })
      .catch((err) => {
        if (active) setErrorMsg(formatErrorMessage(err));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [transport, projectId]);

  const handleRunReview = async () => {
    setRunning(true);
    setErrorMsg(null);
    try {
      await transport.runAnalyst(projectId, "manual");
      await loadReports();
    } catch (err) {
      setErrorMsg(formatErrorMessage(err));
    } finally {
      setRunning(false);
    }
  };

  const patchRecommendation = (
    recId: string,
    updated: Partial<InsightRecommendationItem>,
  ) => {
    setReports((prev) =>
      prev.map((report) => ({
        ...report,
        recommendations: report.recommendations.map((rec) =>
          rec.id === recId ? { ...rec, ...updated } : rec,
        ),
      })),
    );
  };

  const handlePromote = async (rec: InsightRecommendationItem) => {
    if (!transport.promoteInsightRecommendation) return;
    setBusyRecId(rec.id);
    setErrorMsg(null);
    try {
      const res = await transport.promoteInsightRecommendation(
        projectId,
        rec.id,
      );
      patchRecommendation(rec.id, {
        ...res.recommendation,
        status: "promoted",
        promoted: true,
        promoted_entity_kind:
          res.promoted_entity_kind ??
          res.recommendation.promoted_entity_kind ??
          null,
        promoted_entity_id:
          res.promoted_entity_id ??
          res.recommendation.promoted_entity_id ??
          null,
      });
    } catch (err) {
      setErrorMsg(formatErrorMessage(err));
    } finally {
      setBusyRecId(null);
    }
  };

  const handleDismiss = async (rec: InsightRecommendationItem) => {
    if (!transport.dismissInsightRecommendation) return;
    setBusyRecId(rec.id);
    setErrorMsg(null);
    try {
      const res = await transport.dismissInsightRecommendation(
        projectId,
        rec.id,
      );
      patchRecommendation(rec.id, {
        ...res.recommendation,
        status: "dismissed",
        promoted: false,
      });
    } catch (err) {
      setErrorMsg(formatErrorMessage(err));
    } finally {
      setBusyRecId(null);
    }
  };

  if (loading) {
    return (
      <div className="p-8 text-center text-xs text-zinc-500">
        Loading analyst insights...
      </div>
    );
  }

  return (
    <div className="w-full space-y-4 p-5">
      <div className="flex items-center justify-between gap-3 border-b border-zinc-800/80 pb-3">
        <div className="flex items-center gap-2">
          <BarChart3 className="h-4 w-4 text-indigo-400" />
          <h2 className="text-sm font-medium text-zinc-100">
            Analyst Insights
          </h2>
          <span className="rounded-full border border-zinc-800 bg-zinc-900/70 px-2 py-0.5 text-[10px] text-zinc-400 tabular-nums">
            {reports.length} report{reports.length === 1 ? "" : "s"}
          </span>
        </div>

        <button
          type="button"
          onClick={handleRunReview}
          disabled={running}
          className="inline-flex items-center gap-1.5 rounded-md border border-indigo-500/40 bg-indigo-500/15 px-2.5 py-1.5 text-xs font-medium text-indigo-200 transition hover:bg-indigo-500/25 disabled:cursor-not-allowed disabled:opacity-50"
        >
          {running ? (
            <RefreshCw className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <Play className="h-3.5 w-3.5" />
          )}
          {running ? "Running..." : "Run Review"}
        </button>
      </div>

      {errorMsg && (
        <div
          role="alert"
          className="flex items-start justify-between gap-2 rounded-md border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-200"
        >
          <div className="flex items-start gap-2">
            <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400" />
            <span>{errorMsg}</span>
          </div>
          <button
            type="button"
            onClick={() => setErrorMsg(null)}
            aria-label="Dismiss error"
            className="rounded p-0.5 text-rose-300/80 transition hover:bg-rose-500/20 hover:text-rose-100"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      )}

      {reports.length === 0 && (
        <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/30 p-8 text-center text-xs text-zinc-400">
          No performance reports yet. Click{" "}
          <span className="font-medium text-zinc-200">Run Review</span> to
          generate a deterministic 8-suite audit.
        </div>
      )}

      {reports.map((report) => (
        <div
          key={report.id}
          className="space-y-3 rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-4"
        >
          <div className="flex items-start justify-between gap-2">
            <div className="min-w-0">
              <h3 className="text-xs font-medium text-zinc-100">
                {report.title}
              </h3>
              <p className="mt-0.5 whitespace-pre-line text-xs text-zinc-400">
                {report.summary}
              </p>
            </div>
            <span className="shrink-0 text-[11px] text-zinc-500">
              {formatRelativeTime(report.created_at_ms)}
            </span>
          </div>

          {report.metrics.length > 0 && (
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-6">
              {report.metrics.map((m) => (
                <div
                  key={m.label}
                  className="rounded-md border border-zinc-800/80 bg-zinc-950/70 px-2.5 py-2"
                >
                  <div className="text-[10px] text-zinc-500">{m.label}</div>
                  <div
                    className={`mt-0.5 font-mono text-xs font-medium tabular-nums ${
                      m.tone === "bad"
                        ? "text-rose-300"
                        : m.tone === "warn"
                          ? "text-amber-300"
                          : "text-emerald-300"
                    }`}
                  >
                    {m.value}
                  </div>
                </div>
              ))}
            </div>
          )}

          {report.recommendations.length > 0 && (
            <div className="space-y-2 border-t border-zinc-800/70 pt-3">
              <div className="flex items-center gap-1.5 text-[11px] font-medium text-zinc-300">
                <Sparkles className="h-3 w-3 text-indigo-400" />
                Recommendations
              </div>
              {report.recommendations.map((rec) => {
                const status = effectiveRecStatus(rec);
                const isBusy = busyRecId === rec.id;
                const isPruneCancel =
                  rec.kind === "prune" && Boolean(rec.target_entity_id);
                return (
                  <div
                    key={rec.id}
                    className={`flex flex-col gap-2.5 rounded-md border px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between ${
                      status === "dismissed"
                        ? "border-zinc-800/50 bg-zinc-950/35 opacity-60"
                        : "border-zinc-800/70 bg-zinc-950/60"
                    }`}
                  >
                    <div className="min-w-0 space-y-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span
                          className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[10px] uppercase tracking-wide ${kindBadgeStyle(rec.kind)}`}
                        >
                          {rec.kind === "prune" && (
                            <Scissors className="h-2.5 w-2.5" />
                          )}
                          {kindLabel(rec.kind)}
                        </span>
                        {rec.severity && (
                          <span className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                            {rec.severity}
                          </span>
                        )}
                        <span className="text-xs font-medium text-zinc-200">
                          {rec.title}
                        </span>
                      </div>
                      <div className="text-[11px] leading-relaxed text-zinc-400">
                        {rec.rationale}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      {status === "open" ? (
                        <>
                          {transport.promoteInsightRecommendation && (
                            <button
                              type="button"
                              onClick={() => handlePromote(rec)}
                              disabled={isBusy}
                              className={`inline-flex items-center gap-1 rounded-md border px-2.5 py-1 text-[11px] font-medium transition disabled:cursor-not-allowed disabled:opacity-50 ${
                                isPruneCancel
                                  ? "border-rose-500/40 bg-rose-500/15 text-rose-200 hover:bg-rose-500/25"
                                  : "border-indigo-500/40 bg-indigo-500/15 text-indigo-200 hover:bg-indigo-500/25"
                              }`}
                            >
                              {isBusy ? (
                                <RefreshCw className="h-3 w-3 animate-spin" />
                              ) : isPruneCancel ? (
                                <Scissors className="h-3 w-3" />
                              ) : null}
                              {promoteButtonLabel(rec)}
                            </button>
                          )}
                          {transport.dismissInsightRecommendation && (
                            <button
                              type="button"
                              onClick={() => handleDismiss(rec)}
                              disabled={isBusy}
                              className="rounded-md border border-zinc-800 bg-zinc-900/70 px-2 py-1 text-[11px] text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200 disabled:cursor-not-allowed disabled:opacity-50"
                            >
                              Dismiss
                            </button>
                          )}
                        </>
                      ) : status === "promoted" ? (
                        <span className="inline-flex items-center gap-1 rounded-md border border-emerald-500/35 bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-300">
                          <CheckCircle2 className="h-3 w-3" />
                          {rec.promoted_entity_kind === "task_cancelled"
                            ? "Cancelled task"
                            : "Promoted"}
                        </span>
                      ) : (
                        <span className="rounded-md border border-zinc-800 bg-zinc-900/60 px-2 py-0.5 text-[11px] text-zinc-500">
                          Dismissed
                        </span>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}
