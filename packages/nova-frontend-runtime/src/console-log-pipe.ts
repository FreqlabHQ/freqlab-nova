import type { NativeLogData, NativeLogEntry, NativeLogLevel } from "./runtime";

type ConsoleMethodName = "debug" | "log" | "info" | "warn" | "error";

const consoleMethodLevels = {
  debug: "debug",
  log: "info",
  info: "info",
  warn: "warn",
  error: "error",
} as const satisfies Record<ConsoleMethodName, NativeLogLevel>;

let consoleLogPipeInstalled = false;

/**
 * Copies the page's console output to the plugin's log through `writeToLog`.
 *
 * `console.log` is written at the info level and the other methods at their own; the
 * console still prints as before. Installing it again does nothing, and a write that
 * fails never reaches the page.
 */
export function installConsoleLogPipe(writeToLog: (entry: NativeLogEntry) => Promise<unknown> | void): void {
  if (consoleLogPipeInstalled) {
    return;
  }
  consoleLogPipeInstalled = true;

  const originalConsole = {
    debug: console.debug.bind(console),
    log: console.log.bind(console),
    info: console.info.bind(console),
    warn: console.warn.bind(console),
    error: console.error.bind(console),
  } satisfies Record<ConsoleMethodName, (...args: unknown[]) => void>;

  for (const methodName of Object.keys(consoleMethodLevels) as ConsoleMethodName[]) {
    console[methodName] = (...args: unknown[]) => {
      originalConsole[methodName](...args);
      try {
        const result = writeToLog({
          level: consoleMethodLevels[methodName],
          message: formatConsoleArgs(args),
        });
        if (result instanceof Promise) {
          void result.catch(() => undefined);
        }
      } catch {
        // Logging must never break GUI behavior.
      }
    };
  }
}

/** Most characters of one console call sent to the plugin's log: each is a call to the host. */
const MAX_MESSAGE_CHARS = 4096;

/** A console call's arguments as one log line, cut at `MAX_MESSAGE_CHARS`. */
export function formatConsoleArgs(args: unknown[]): string {
  const message = args.map(formatConsoleValue).join(" ");
  if (message.length <= MAX_MESSAGE_CHARS) {
    return message;
  }
  return `${message.slice(0, MAX_MESSAGE_CHARS)}... (${message.length - MAX_MESSAGE_CHARS} more characters)`;
}

function formatConsoleValue(value: unknown): string {
  if (typeof value === "string") {
    return value;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  if (typeof value === "bigint") {
    return `${value.toString()}n`;
  }
  if (typeof value === "symbol") {
    return value.toString();
  }
  if (typeof value === "function") {
    return `[Function ${value.name || "anonymous"}]`;
  }
  if (value === null || value === undefined) {
    return String(value);
  }
  if (value instanceof Error) {
    return value.stack || `${value.name}: ${value.message}`;
  }
  return binarySummary(value) ?? stringifyObject(value);
}

/**
 * A buffer or typed array as its type and length (`Float32Array(1024)`), not its contents:
 * a signal buffer written out index by index would be megabytes of log.
 */
function binarySummary(value: object): string | undefined {
  if (value instanceof ArrayBuffer) {
    return `ArrayBuffer(${value.byteLength})`;
  }
  if (!ArrayBuffer.isView(value)) {
    return undefined;
  }
  const length = value instanceof DataView ? value.byteLength : (value as unknown as ArrayLike<unknown>).length;
  return `${value.constructor.name}(${length})`;
}

function stringifyObject(value: object): string {
  try {
    return JSON.stringify(value, createJsonReplacer());
  } catch {
    return Object.prototype.toString.call(value);
  }
}

function createJsonReplacer() {
  // The objects from the root down to the one being written. Only an object found among
  // its own ancestors is circular; one that appears twice side by side is written twice.
  const ancestors: object[] = [];
  return function (this: unknown, _key: string, value: unknown): NativeLogData | undefined {
    if (typeof value === "bigint") {
      return `${value.toString()}n`;
    }
    if (typeof value === "function") {
      return `[Function ${value.name || "anonymous"}]`;
    }
    if (typeof value === "symbol") {
      return value.toString();
    }
    if (value instanceof Error) {
      return {
        name: value.name,
        message: value.message,
        stack: value.stack ?? null,
      };
    }
    if (value && typeof value === "object") {
      const summary = binarySummary(value);
      if (summary) {
        return summary;
      }
      // `this` is the object holding `value`: back up to it, leaving its finished children.
      while (ancestors.length > 0 && ancestors[ancestors.length - 1] !== this) {
        ancestors.pop();
      }
      if (ancestors.includes(value)) {
        return "[Circular]";
      }
      ancestors.push(value);
    }
    // Everything else JSON.stringify hands a replacer is already JSON data, or undefined.
    return value as NativeLogData | undefined;
  };
}
