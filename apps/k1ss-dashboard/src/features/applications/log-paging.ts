import type { LogPage } from "./schemas";

/** How often a running build log is read again. */
export const LOG_POLL_MS = 2000;
/** The most bytes the controller returns in one log page. */
export const LOG_PAGE_BYTES = 256 * 1024;
/** The most log characters kept in memory; older text is dropped. */
export const LOG_MEMORY_LIMIT = 2 * 1024 * 1024;

export type LogBuffer = { text: string; trimmed: boolean };

/**
 * The next log read after `page`, requested at `offset`: none once the log is
 * complete, at once after a full page, otherwise after the poll interval.
 */
export function nextLogRequest(offset: number, page: LogPage) {
  if (page.complete) return null;
  const full = page.nextOffset - offset >= LOG_PAGE_BYTES;
  return { offset: page.nextOffset, delay: full ? 0 : LOG_POLL_MS };
}

/** Appends `text` and keeps only the last `limit` characters. */
export function appendLog(buffer: LogBuffer, text: string, limit = LOG_MEMORY_LIMIT): LogBuffer {
  const joined = buffer.text + text;
  if (joined.length <= limit) return { text: joined, trimmed: buffer.trimmed };
  return { text: joined.slice(joined.length - limit), trimmed: true };
}
