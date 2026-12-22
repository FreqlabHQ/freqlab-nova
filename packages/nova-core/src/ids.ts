const encoder = new TextEncoder();

/**
 * FNV-1a 32-bit hash of a key's UTF-8 bytes, as Rust computes it (`nova_params::fnv1a_32`).
 * Signal IDs and message tags (`client.sendMessage(name)`) are these hashes.
 */
export function fnv1a32(key: string): number {
  let hash = 0x811c9dc5;
  // ASCII keys (the common case) hash without encoding.
  let ascii = true;
  for (let i = 0; i < key.length; i += 1) {
    if (key.charCodeAt(i) > 0x7f) {
      ascii = false;
      break;
    }
  }
  if (ascii) {
    for (let i = 0; i < key.length; i += 1) {
      hash ^= key.charCodeAt(i);
      hash = Math.imul(hash, 0x01000193) >>> 0;
    }
  } else {
    for (const byte of encoder.encode(key)) {
      hash ^= byte;
      hash = Math.imul(hash, 0x01000193) >>> 0;
    }
  }
  return hash >>> 0;
}

/** A parameter's host ID: FNV-1a with the top bit cleared (VST3 reserves higher IDs). */
export function paramId(key: string): number {
  return (fnv1a32(key) & 0x7fffffff) >>> 0;
}
