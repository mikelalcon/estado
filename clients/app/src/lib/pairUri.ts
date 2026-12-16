/**
 * Pure parser for Estado pairing inputs:
 * - Native LAN TLS pairing URIs: `estado://pair?addr=...[&addr=...][&fp=...][&name=...][&code=...]`
 * - Standard HTTP(S) pairing URLs: `https://host:port/pair?code=...[&fp=...][&name=...]`
 * - Raw 5-minute pairing codes paired with an explicit server base URL (or `estado://pair` URI)
 */

export interface ParsedPairInput {
  baseUrl: string;
  code: string;
  tlsSha256?: string;
  addrs?: string[];
  name?: string;
}

export function normalizeServerAddr(
  rawAddr: string,
  preferHttps: boolean,
): string {
  const clean = rawAddr.trim().replace(/\/+$/, "");
  if (!clean) return "";
  if (/^https?:\/\//i.test(clean)) return clean;
  return `${preferHttps ? "https" : "http"}://${clean}`;
}

function parseEstadoPairUri(uri: string): ParsedPairInput | null {
  const trimmed = uri.trim();
  if (!/^estado:\/\/pair(?:\?|$)/i.test(trimmed)) return null;
  const qIdx = trimmed.indexOf("?");
  const params = new URLSearchParams(qIdx >= 0 ? trimmed.slice(qIdx + 1) : "");
  const fp = params.get("fp")?.trim().toLowerCase() || undefined;
  const rawAddrs = params
    .getAll("addr")
    .flatMap((v) => v.split(","))
    .map((v) => normalizeServerAddr(v, true))
    .filter(Boolean);
  const addrs = Array.from(new Set(rawAddrs));
  const code = (params.get("code") ?? params.get("token") ?? "").trim();
  const name = params.get("name")?.trim() || undefined;
  return {
    baseUrl: addrs[0] ?? "",
    code,
    tlsSha256: fp,
    addrs: addrs.length > 0 ? addrs : undefined,
    name,
  };
}

export function parsePairInput(
  rawUrlOrCode: string,
  fallbackBaseUrl?: string,
): ParsedPairInput {
  const trimmed = rawUrlOrCode.trim();
  const cleanFallback = (fallbackBaseUrl || "").trim();

  // 1. Native `estado://pair?addr=...&fp=...&name=...[&code=...]` URI in primary input
  const primaryEstado = parseEstadoPairUri(trimmed);
  if (primaryEstado) {
    return {
      ...primaryEstado,
      baseUrl: primaryEstado.baseUrl || cleanFallback.replace(/\/+$/, ""),
    };
  }

  // 2. `estado://pair?...` pasted into the Server URL field with a raw code in the code box
  const fallbackEstado = parseEstadoPairUri(cleanFallback);
  if (fallbackEstado) {
    return {
      ...fallbackEstado,
      code: trimmed || fallbackEstado.code,
    };
  }

  // 3. Standard HTTP(S) pairing URL (`https://host:port/pair?code=...[&fp=...][&name=...]`)
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      const code = parsed.searchParams.get("code")?.trim() ?? "";
      const fp =
        parsed.searchParams.get("fp")?.trim().toLowerCase() || undefined;
      const name = parsed.searchParams.get("name")?.trim() || undefined;
      const baseUrl = `${parsed.protocol}//${parsed.host}`;
      if (code || fp) {
        return {
          baseUrl,
          code,
          tlsSha256: fp,
          addrs: [baseUrl],
          name,
        };
      }
    }
  } catch {
    // Not a full URL; treat as raw pairing code with explicit baseUrl
  }

  const normalizedBase = cleanFallback.replace(/\/+$/, "");
  return {
    baseUrl: normalizedBase,
    code: trimmed,
    addrs: normalizedBase ? [normalizedBase] : undefined,
  };
}
