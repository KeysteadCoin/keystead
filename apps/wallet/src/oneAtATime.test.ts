// The poll guard behind the screens' refresh timers (the 0.2.0 hang).
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useEffect } from "react";
import { oneAtATime, useLanes, useOneAtATime } from "./oneAtATime";

describe("useOneAtATime", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("starts no second round while a call of the first never answers", () => {
    // A command Rust never answers.
    const command = vi.fn(() => new Promise<never>(() => undefined));
    renderHook(() => {
      const refresh = useOneAtATime(() => Promise.all([command(), command()]));
      useEffect(() => {
        refresh.poll();
        const timer = setInterval(refresh.poll, 2000);
        return () => clearInterval(timer);
      }, [refresh]);
    });
    expect(command).toHaveBeenCalledTimes(2);
    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(command).toHaveBeenCalledTimes(2);
  });

  it("polls again once the round is answered, and a refresh asked meanwhile runs after it", async () => {
    let answer: () => void = () => undefined;
    const command = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const { result } = renderHook(() => useOneAtATime(command));
    result.current.poll();
    result.current.poll();
    result.current.now();
    expect(command).toHaveBeenCalledTimes(1);
    await act(async () => {
      answer();
    });
    // The refresh asked while the round was out.
    expect(command).toHaveBeenCalledTimes(2);
    await act(async () => {
      answer();
    });
    result.current.poll();
    expect(command).toHaveBeenCalledTimes(3);
  });

  it("starts nothing after unmount, not even a refresh asked for meanwhile", async () => {
    let answer: () => void = () => undefined;
    const command = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const { result, unmount } = renderHook(() => useOneAtATime(command));
    const rounds = result.current;
    rounds.poll();
    rounds.now();
    unmount();
    await act(async () => {
      answer();
    });
    rounds.poll();
    rounds.now();
    expect(command).toHaveBeenCalledTimes(1);
  });

  it("the effect-local guard skips while a round is out", async () => {
    let answer: () => void = () => undefined;
    const command = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const tick = oneAtATime(command);
    tick();
    tick();
    expect(command).toHaveBeenCalledTimes(1);
    await act(async () => {
      answer();
    });
    tick();
    expect(command).toHaveBeenCalledTimes(2);
  });

  it("a failed round doesn't stop the next one", async () => {
    const command = vi.fn(() => Promise.reject(new Error("locked")));
    const { result } = renderHook(() => useOneAtATime(command));
    await act(async () => {
      result.current.poll();
    });
    await act(async () => {
      result.current.poll();
    });
    expect(command).toHaveBeenCalledTimes(2);
  });
});

describe("useLanes", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("keeps polling the other figures while one call never answers", async () => {
    const stuck = vi.fn(() => new Promise<never>(() => undefined));
    const quick = vi.fn(() => Promise.resolve());
    const { result } = renderHook(() => {
      const lanes = useLanes({ stuck, quick }, 6000);
      useEffect(() => {
        lanes.poll();
        const timer = setInterval(lanes.poll, 2000);
        return () => clearInterval(timer);
      }, [lanes.poll]);
      return lanes;
    });
    expect(stuck).toHaveBeenCalledTimes(1);
    expect(quick).toHaveBeenCalledTimes(1);
    // The first answers arrive.
    await act(async () => undefined);
    for (let i = 0; i < 5; i++) {
      await act(async () => {
        vi.advanceTimersByTime(2000);
      });
    }
    // The stuck one is never asked again beside its own call ...
    expect(stuck).toHaveBeenCalledTimes(1);
    // ... and never held the other back.
    expect(quick).toHaveBeenCalledTimes(6);
    expect(result.current.stale.has("stuck")).toBe(true);
    expect(result.current.stale.has("quick")).toBe(false);
  });

  it("says updating only past the timeout, and stops once answered", async () => {
    let answer: () => void = () => undefined;
    const slow = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const { result } = renderHook(() => useLanes({ slow }, 6000));
    act(() => result.current.poll());
    act(() => {
      vi.advanceTimersByTime(5999);
    });
    expect(result.current.stale.has("slow")).toBe(false);
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(result.current.stale.has("slow")).toBe(true);
    await act(async () => {
      answer();
    });
    expect(result.current.stale.has("slow")).toBe(false);
    // An answer in time never shows it at all.
    act(() => result.current.poll());
    await act(async () => {
      answer();
    });
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(result.current.stale.has("slow")).toBe(false);
  });

  it("a refresh asked while a call is out runs once after it, never beside it", async () => {
    let answer: () => void = () => undefined;
    const call = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const { result } = renderHook(() => useLanes({ call }, 6000));
    act(() => result.current.poll());
    act(() => {
      result.current.now();
      result.current.now();
    });
    expect(call).toHaveBeenCalledTimes(1);
    await act(async () => {
      answer();
    });
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("starts nothing and marks nothing after unmount", async () => {
    let answer: () => void = () => undefined;
    const call = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const { result, unmount } = renderHook(() => useLanes({ call }, 6000));
    const lanes = result.current;
    act(() => lanes.poll());
    lanes.now();
    unmount();
    vi.advanceTimersByTime(10_000);
    await act(async () => {
      answer();
    });
    lanes.poll();
    lanes.now();
    expect(call).toHaveBeenCalledTimes(1);
  });

  it("marks a figure whose call failed until a call of it succeeds", async () => {
    let fail = true;
    const call = vi.fn(() => (fail ? Promise.reject(new Error("closed")) : Promise.resolve()));
    const { result } = renderHook(() => useLanes({ call }, 6000));
    await act(async () => result.current.poll());
    expect(result.current.stale.has("call")).toBe(true);
    fail = false;
    await act(async () => result.current.poll());
    expect(result.current.stale.has("call")).toBe(false);
  });

  it("a lane that throws counts as failed and is asked again", async () => {
    const call = vi.fn(() => {
      throw new Error("no");
    });
    const { result } = renderHook(() => useLanes({ call }, 6000));
    await act(async () => result.current.poll());
    expect(result.current.stale.has("call")).toBe(true);
    await act(async () => result.current.poll());
    expect(call).toHaveBeenCalledTimes(2);
  });

  it("now() on an idle lane starts it at once", () => {
    const call = vi.fn(() => Promise.resolve());
    const { result } = renderHook(() => useLanes({ call }, 6000));
    act(() => result.current.now());
    expect(call).toHaveBeenCalledTimes(1);
  });

  it("kick runs one lane only, once after its call that is out", async () => {
    let answer: () => void = () => undefined;
    const a = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          answer = resolve;
        }),
    );
    const b = vi.fn(() => Promise.resolve());
    const { result } = renderHook(() => useLanes({ a, b }, 6000));
    act(() => result.current.kick("a"));
    act(() => result.current.kick("a"));
    expect(a).toHaveBeenCalledTimes(1);
    expect(b).not.toHaveBeenCalled();
    await act(async () => {
      answer();
    });
    expect(a).toHaveBeenCalledTimes(2);
  });
});
