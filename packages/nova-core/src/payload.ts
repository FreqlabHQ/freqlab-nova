/** Most bytes one binary message carries (`MAX_PAYLOAD_BYTES` in Rust). */
export const MAX_PAYLOAD_BYTES = 64 * 1024;

/** Whether `bytes` fits in one binary message. */
export const fitsPayload = (bytes: Uint8Array): boolean => bytes.length <= MAX_PAYLOAD_BYTES;

/** Throws for a binary message too long for the DSP's buffer. */
export function checkPayloadSize(bytes: Uint8Array): void {
  if (!fitsPayload(bytes)) throw new RangeError(`a binary message carries at most ${MAX_PAYLOAD_BYTES} bytes`);
}
