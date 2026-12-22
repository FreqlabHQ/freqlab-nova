/**
 * The signal wire format (nova_signal batches, v1), for tests and tools that feed an editor
 * signals or read what a plugin sent.
 *
 * An editor never needs it: the client decodes batches into `client.signals`.
 *
 * @packageDocumentation
 */
export {
  SIGNAL_KIND_CODES,
  base64ToBuffer,
  bufferToBase64,
  decodeBatch,
  encodeBatch,
  forEachFrame,
  type DecodedFrame,
  type EncodableFrame,
} from "./signals";
