// Asks Rust for something now and again every `ms` while the screen using
// it is mounted; the timer stops on unmount. A call still running is never
// overlapped by the next, and an answer that arrives after unmount is
// dropped.
import { useCallback, useEffect, useRef, useState } from "react";
import { errorText } from "../../api";

export type Poll<T> = {
  data: T | undefined;
  /** The last call's error in plain words, cleared by the next success. */
  error: string | null;
  /** Asks again now (after an action changed things). */
  refresh: () => void;
};

export function usePoll<T>(
  load: () => Promise<T>,
  ms: number,
  key: unknown = null,
  /** False pauses it (no calls, no timer); true starts it again. */
  enabled = true,
): Poll<T> {
  const [data, setData] = useState<T | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const loadRef = useRef(load);
  loadRef.current = load;
  const live = useRef(true);
  const busy = useRef(false);
  const again = useRef(false);

  const run = useCallback(() => {
    if (busy.current) {
      // Asked again while a call runs: ask once more when it ends.
      again.current = true;
      return;
    }
    busy.current = true;
    again.current = false;
    const done = () => {
      busy.current = false;
      if (again.current && live.current) run();
    };
    let p: Promise<T>;
    try {
      p = loadRef.current();
    } catch (e) {
      busy.current = false;
      setError(errorText(e));
      return;
    }
    p.then(
      (v) => {
        if (live.current) {
          setData(v);
          setError(null);
        }
        done();
      },
      (e) => {
        if (live.current) setError(errorText(e));
        done();
      },
    );
  }, []);

  useEffect(() => {
    if (!enabled) return;
    live.current = true;
    run();
    const timer = setInterval(run, ms);
    return () => {
      live.current = false;
      clearInterval(timer);
    };
  }, [run, ms, key, enabled]);

  return { data, error, refresh: run };
}
