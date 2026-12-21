// Predict (wallet-prototype.dc.html, Predict; PREDICTION_MARKETS.md): yes or
// no on questions the chain answers by itself. Advanced mode only, testnet
// first, and behind a legal review before real money. The preview shows
// the kinds of questions; nobody can take part yet. Its words are plain
// prediction words, never betting ones (owner, 2026-11-01), as Games' are.
import { useMessages } from "../../i18n";
import { PreviewNote, SoonButton, SoonTitle } from "./common";
import { SAMPLE_PREDICT, type PredictData } from "./Predict.data";
import "./predict.css";

export function Predict({
  data = SAMPLE_PREDICT,
}: {
  advanced?: boolean;
  go?: (to: string) => void;
  data?: PredictData;
}) {
  const m = useMessages();
  const t = m.soon.predict;
  return (
    <section className="soon-page predict" aria-label={t.title}>
      <SoonTitle title={t.title} />
      <div className="soon-card predict-intro">
        <h2>{t.heading}</h2>
        <p>{t.intro}</p>
        <p className="soon-fine">{t.arrives}</p>
      </div>
      <PreviewNote>{t.previewNote}</PreviewNote>
      <p className="predict-lead">{t.lead}</p>
      <ul className="predict-grid" aria-label={t.sampleQuestions}>
        {data.questions.map((q) => (
          <li key={q.id} className="predict-q">
            <p className="predict-kind">{q.kind}</p>
            <p className="predict-question">{q.question}</p>
            <p className="predict-odds">{t.odds(q.yesPct, 100 - q.yesPct)}</p>
            <div className="predict-actions">
              <SoonButton why={t.opensLater}>{t.yes}</SoonButton>
              <SoonButton why={t.opensLater}>{t.no}</SoonButton>
            </div>
          </li>
        ))}
      </ul>
      <p className="soon-fine">{t.feeNote(Math.round(data.fee * 100))}</p>
    </section>
  );
}
