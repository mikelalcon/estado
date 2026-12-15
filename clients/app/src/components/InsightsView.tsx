import { useEffect, useState } from "react";
import { BarChart3, Sparkles } from "lucide-react";
import type { EstadoTransport } from "../transport/types";
import type { InsightReport } from "../types/estado";
import { formatRelativeTime } from "../lib/workflow";

interface InsightsViewProps {
  transport: EstadoTransport;
  projectId: string;
}

/**
 * Conditional Analyst Insights View (78.8).
 * Strictly unreachable / hidden from top nav when `insights_count === 0`.
 */
export function InsightsView({ transport, projectId }: InsightsViewProps) {
  const [reports, setReports] = useState<InsightReport[]>([]);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    setLoading(true);
    (transport.listInsights?.(projectId) ?? Promise.resolve([]))
      .then(setReports)
      .finally(() => setLoading(false));
  }, [transport, projectId]);

  if (loading) {
    return (
      <div className="p-8 text-center text-xs text-zinc-500">
        Loading analyst insights...
      </div>
    );
  }

  return (
    <div className="mx-auto max-w-4xl space-y-4 px-4 py-6">
      <div className="flex items-center justify-between border-b border-zinc-800/80 pb-3">
        <div className="flex items-center gap-2">
          <BarChart3 className="h-4 w-4 text-indigo-400" />
          <h2 className="text-sm font-medium text-zinc-100">
            Analyst Insights
          </h2>
        </div>
        <span className="text-[11px] text-zinc-500">
          {reports.length} report{reports.length === 1 ? "" : "s"}
        </span>
      </div>

      {reports.map((report) => (
        <div
          key={report.id}
          className="rounded-lg border border-zinc-800/80 bg-zinc-900/40 p-4 space-y-3"
        >
          <div className="flex items-start justify-between gap-2">
            <div>
              <h3 className="text-xs font-medium text-zinc-100">
                {report.title}
              </h3>
              <p className="mt-0.5 text-xs text-zinc-400">{report.summary}</p>
            </div>
            <span className="shrink-0 text-[11px] text-zinc-500">
              {formatRelativeTime(report.created_at_ms)}
            </span>
          </div>

          {report.metrics.length > 0 && (
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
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
            <div className="space-y-1.5 border-t border-zinc-800/70 pt-2.5">
              <div className="flex items-center gap-1.5 text-[11px] font-medium text-zinc-300">
                <Sparkles className="h-3 w-3 text-indigo-400" />
                Recommendations
              </div>
              {report.recommendations.map((rec) => (
                <div
                  key={rec.id}
                  className="flex items-center justify-between gap-3 rounded-md border border-zinc-800/70 bg-zinc-950/60 px-3 py-2"
                >
                  <div>
                    <div className="text-xs text-zinc-200">{rec.title}</div>
                    <div className="text-[11px] text-zinc-500">
                      {rec.rationale}
                    </div>
                  </div>
                  <span className="shrink-0 rounded border border-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                    {rec.kind}
                  </span>
                </div>
              ))}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}
