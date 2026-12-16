import { addLine, addStatus, createLog } from "./release-logs.js";

const streams = new Map();

export function subscribe(url, listener) {
  let stream = streams.get(url);
  if (!stream) {
    const opened = {
      log: createLog(),
      connected: true,
      done: false,
      listeners: new Set(),
      source: new EventSource(url),
    };
    stream = opened;
    streams.set(url, opened);
    const changed = () => {
      for (const each of opened.listeners) each();
    };
    const on = (type, add) =>
      opened.source.addEventListener(type, (e) => {
        try {
          add(opened.log, JSON.parse(e.data));
        } catch (err) {
          console.warn("[release-logs] bad event:", err);
          return;
        }
        changed();
      });
    on("log", addLine);
    on("status", addStatus);
    opened.source.addEventListener("done", () => {
      opened.done = true;
      changed();
    });
    opened.source.addEventListener("error", () => {
      opened.source.close();
      opened.connected = false;
      if (streams.get(url) === opened) streams.delete(url);
      changed();
    });
  }
  stream.listeners.add(listener);
  return {
    stream,
    close() {
      stream.listeners.delete(listener);
      if (stream.listeners.size === 0) {
        stream.source.close();
        if (streams.get(url) === stream) streams.delete(url);
      }
    },
  };
}
