import { useEffect, useRef, useState } from "react";
import type { ImportJob } from "../types";

interface EventCallbacks {
  onSnapshot: (imports: ImportJob[], stats: Record<string, unknown>) => void;
  onImport: (job: ImportJob) => void;
  onStats: (payload: Record<string, unknown>) => void;
}

export function useEventStream(callbacks: EventCallbacks): boolean {
  const [connected, setConnected] = useState(false);
  const callbacksRef = useRef(callbacks);
  callbacksRef.current = callbacks;

  useEffect(() => {
    const source = new EventSource("/api/events");
    const snapshot = (event: MessageEvent) => {
      try {
        const data = JSON.parse(event.data) as {
          imports: ImportJob[];
          stats: Record<string, unknown>;
        };
        callbacksRef.current.onSnapshot(data.imports || [], data.stats || {});
      } catch {
        // A malformed frame should not tear down the stream.
      }
    };
    const imported = (event: MessageEvent) => {
      try {
        callbacksRef.current.onImport(JSON.parse(event.data) as ImportJob);
      } catch {
        // Ignore malformed frame.
      }
    };
    const stats = (event: MessageEvent) => {
      try {
        callbacksRef.current.onStats(JSON.parse(event.data) as Record<string, unknown>);
      } catch {
        // Ignore malformed frame.
      }
    };
    source.addEventListener("open", () => setConnected(true));
    source.addEventListener("snapshot", snapshot);
    source.addEventListener("import", imported);
    source.addEventListener("stats", stats);
    source.addEventListener("error", () => setConnected(false));
    return () => {
      source.removeEventListener("snapshot", snapshot);
      source.removeEventListener("import", imported);
      source.removeEventListener("stats", stats);
      source.close();
    };
  }, []);

  return connected;
}
