import { useCallback, useEffect, useRef, useState } from "react";
import { command, desktop, errorMessage } from "./bridge";
import { remoteSessions } from "./remote";
import type { RemoteStatus } from "./types";

export function useRemoteStatus() {
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const polling = useRef(false);
  const pollDelay = useRef(1000);
  const mounted = useRef(false);
  const refresh = useCallback(async () => {
    if (!desktop || polling.current) return;
    polling.current = true;
    try {
      const result = await command<RemoteStatus>("get_remote_status");
      if (mounted.current) {
        pollDelay.current = remoteSessions(result).length ? 500 : 1000;
        setStatus(result);
        setError(null);
      }
    } catch (failure) {
      if (mounted.current) setError(errorMessage(failure));
    } finally {
      polling.current = false;
    }
  }, []);
  useEffect(() => {
    mounted.current = true;
    let disposed = false;
    let timer: number | undefined;
    const poll = async () => {
      await refresh();
      if (!disposed)
        timer = window.setTimeout(() => void poll(), pollDelay.current);
    };
    void poll();
    return () => {
      disposed = true;
      mounted.current = false;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [refresh]);
  return { status, error, refresh };
}
