// One round of a poll at a time. A screen that asks Rust every few seconds
// must not send a new round while the last one is still unanswered: in
// 0.2.0 the 2-second refresh kept sending about 14 calls per round
// whatever happened to the last ones, and once Rust slowed down they piled
// up until no screen got an answer (the "loading forever" hang).
import { useEffect, useMemo, useRef, useState } from "react";

export type OneAtATime = {
  /** For the timer: does nothing while a round is still out. */
  poll: () => void;
  /**
   * For "show fresh figures now" (after an action): runs at once, or, while
   * a round is out, once more when it ends, so the change is never missed.
   */
  now: () => void;
};

/**
 * The same rule for a poll set up inside one effect: the returned function
 * starts a round of `load` unless the last one is still out. The effect's
 * cleanup clears its timer, so nothing starts after unmount.
 */
export function oneAtATime(load: () => Promise<unknown>): () => void {
  let busy = false;
  return () => {
    if (busy) return;
    busy = true;
    let round: Promise<unknown>;
    try {
      round = load();
    } catch {
      round = Promise.resolve();
    }
    void Promise.resolve(round)
      .catch(() => undefined)
      .finally(() => {
        busy = false;
      });
  };
}

/**
 * Wraps `load` (one round: resolves when every call of it is answered) so
 * that rounds never overlap. The latest `load` is used each time. Nothing
 * starts once the component is gone, not even a refresh asked for while
 * its last round was out.
 */
export function useOneAtATime(load: () => Promise<unknown>): OneAtATime {
  const loadRef = useRef(load);
  loadRef.current = load;
  const busy = useRef(false);
  const again = useRef(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return useMemo(() => {
    const start = () => {
      if (!mounted.current) return;
      busy.current = true;
      again.current = false;
      let round: Promise<unknown>;
      try {
        round = loadRef.current();
      } catch {
        round = Promise.resolve();
      }
      void Promise.resolve(round)
        .catch(() => undefined)
        .finally(() => {
          busy.current = false;
          if (again.current) start();
        });
    };
    return {
      poll: () => {
        if (!busy.current) start();
      },
      now: () => {
        if (busy.current) again.current = true;
        else start();
      },
    };
  }, []);
}

/** How long a figure may wait for its answer before it shows "updating". */
export const FIGURE_TIMEOUT_MS = 6000;

export type Lanes<K extends string> = {
  /** For the timer: starts every lane whose last call has been answered. */
  poll: () => void;
  /** For "show fresh figures now": every lane at once, or right after its call that is out. */
  now: () => void;
  /** `now` for one lane (a figure that depends on another's answer). */
  kick: (key: K) => void;
  /** The lanes whose call has been out longer than the timeout: their figure is the last one shown. */
  stale: ReadonlySet<K>;
};

/**
 * One poll lane per figure, each one call at a time on its own, so one slow
 * call never holds up the others (the top-level refresh asked 14 calls as
 * one round, so one stuck call froze every figure). A lane whose call is out
 * longer than `timeoutMs`, or whose last call failed, keeps its last value
 * and is listed in `stale` until a call of it succeeds; its next call waits
 * for the one out, never piling up. A lane's function should reject on
 * failure (not swallow it), so its figure is marked. The lane names must
 * not change between renders.
 */
export function useLanes<K extends string>(
  lanes: Record<K, () => Promise<unknown>>,
  timeoutMs: number = FIGURE_TIMEOUT_MS,
): Lanes<K> {
  const lanesRef = useRef(lanes);
  lanesRef.current = lanes;
  const mounted = useRef(true);
  const [stale, setStale] = useState<ReadonlySet<K>>(() => new Set<K>());
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const control = useMemo(() => {
    const busy = new Set<K>();
    const again = new Set<K>();
    const mark = (key: K, on: boolean) => {
      if (!mounted.current) return;
      setStale((prev) => {
        if (prev.has(key) === on) return prev;
        const next = new Set(prev);
        if (on) next.add(key);
        else next.delete(key);
        return next;
      });
    };
    const start = (key: K) => {
      if (!mounted.current) return;
      busy.add(key);
      again.delete(key);
      const timer = setTimeout(() => mark(key, true), timeoutMs);
      let call: Promise<unknown>;
      try {
        call = lanesRef.current[key]();
      } catch (e) {
        call = Promise.reject(e);
      }
      void Promise.resolve(call)
        .then(
          () => true,
          () => false,
        )
        .then((answered) => {
          clearTimeout(timer);
          busy.delete(key);
          // Failed: the figure shown is the last good one, so it is marked.
          mark(key, !answered);
          if (again.has(key)) start(key);
        });
    };
    const keys = () => Object.keys(lanesRef.current) as K[];
    const kick = (key: K) => {
      if (busy.has(key)) again.add(key);
      else start(key);
    };
    return {
      kick,
      poll: () => {
        for (const key of keys()) if (!busy.has(key)) start(key);
      },
      now: () => {
        for (const key of keys()) kick(key);
      },
    };
  }, [timeoutMs]);
  return useMemo(() => ({ ...control, stale }), [control, stale]);
}
