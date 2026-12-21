// Taxes and reports (wallet-prototype.dc.html; opened from Home's "Tax
// report" button): a year's income, trades and fees in one place, and CSV
// downloads built on this computer, never uploaded. "Full history (CSV)"
// is real (app-core's history_csv.rs); the year totals and the tax report
// stay a preview until Keystead can value history in dollars.
import { useState } from "react";
import { api, errorText, type HistoryExport } from "../../api";
import { ErrorNote } from "../../components";
import { messages, useMessages } from "../../i18n";
import { PreviewNote, SoonButton, SoonTitle, Stat, num, usd } from "./common";
import { SAMPLE_REPORTS, type ReportsData } from "./Reports.data";
import "./reports.css";

/** What the screen says once the file is saved: never a silent cut. */
export function savedText(saved: HistoryExport): string[] {
  const t = messages().soon.reports;
  const rows = t.rows(saved.rows, num(saved.rows));
  const lines = [
    saved.complete_from
      ? t.savedPartial(rows, saved.file, saved.complete_from)
      : t.saved(saved.file, rows),
  ];
  for (const why of saved.left_out) lines.push(t.notIncluded(why));
  return lines;
}

export function Reports({
  data = SAMPLE_REPORTS,
}: {
  advanced?: boolean;
  go?: (to: string) => void;
  data?: ReportsData;
}) {
  const m = useMessages();
  const r = m.soon.reports;
  const [year, setYear] = useState(data.years[0]);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState<HistoryExport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const t = data.totals.find((x) => x.year === year) ?? null;
  const signed = (n: number) => (n > 0 ? `+${usd(n)}` : usd(n));

  async function saveHistory() {
    setSaving(true);
    setError(null);
    try {
      const result = await api.exportHistoryCsv();
      if (result) setSaved(result);
    } catch (e) {
      setError(errorText(e));
    }
    setSaving(false);
  }

  return (
    <section className="soon-page reports" aria-label={r.title}>
      <SoonTitle title={r.title} />
      <p className="reports-intro">{r.intro}</p>
      <PreviewNote>{r.previewNote}</PreviewNote>
      <div className="soon-chips reports-years" role="group" aria-label={r.year}>
        {data.years.map((y) => (
          <button key={y} type="button" className="chip" aria-pressed={y === year} onClick={() => setYear(y)}>
            {y}
          </button>
        ))}
      </div>
      {t ? (
        <div className="reports-tiles">
          <Stat label={r.miningIncome} value={usd(t.miningIncome)} hint={r.miningIncomeHint} />
          <Stat label={r.stakingIncome} value={usd(t.stakingIncome)} hint={r.stakingIncomeHint} />
          <Stat label={r.poolFees} value={usd(t.poolFees)} hint={r.poolFeesHint} />
          <Stat label={r.trades} value={String(t.trades)} hint={r.tradesHint} />
          <Stat
            label={r.gains}
            value={signed(t.gains)}
            hint={r.gainsHint}
            tone={t.gains < 0 ? "neg" : undefined}
          />
          <Stat label={r.networkFees} value={usd(t.networkFees)} hint={r.networkFeesHint} />
        </div>
      ) : (
        <p className="soon-card reports-none" role="status">
          {r.noActivity(year)}
        </p>
      )}
      <div className="soon-card reports-download">
        <h2>{r.download}</h2>
        <div className="reports-buttons">
          <SoonButton primary why={r.taxReportWhy}>
            {r.taxReport(year)}
          </SoonButton>
          <button type="button" onClick={saveHistory} disabled={saving}>
            {saving ? r.saving : r.fullHistory}
          </button>
        </div>
        <ErrorNote message={error} />
        {saved && (
          <div role="status" className="reports-saved">
            {savedText(saved).map((line) => (
              <p key={line}>{line}</p>
            ))}
          </div>
        )}
        <p className="soon-fine">{r.fine}</p>
      </div>
    </section>
  );
}
