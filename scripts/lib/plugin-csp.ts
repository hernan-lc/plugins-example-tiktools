/**
 * Canonical Content-Security-Policy meta content for webview plugin
 * documents. It mirrors the host asset-server header
 * (`crates/tiktools-desktop/src/plugin_webview/assets.rs`,
 * `PLUGIN_CONTENT_SECURITY_POLICY`) with the documented transformations:
 * `frame-ancestors`/`frame-src` are header-only and drop out, and every
 * resource directive additionally lists `'self'` first so plain http
 * dev/preview servers (no host header) still load the bundle.
 *
 * The scheme source (`tiktools-plugin:`) is mandatory because framed plugin
 * documents carry an opaque origin, so `'self'` alone never matches there,
 * and `http://tiktools-plugin.app` is the Windows WebView2 rewrite host.
 * `check.ts` verifies every webview plugin index.html carries exactly this
 * meta and cross-checks it against the host policy when a TikTools checkout
 * is available, so neither copy can drift silently.
 */
export const PLUGIN_UI_CSP =
  "default-src 'none'; base-uri 'none'; object-src 'none'; form-action 'none';" +
  " script-src 'self' tiktools-plugin: http://tiktools-plugin.app;" +
  " style-src 'self' tiktools-plugin: http://tiktools-plugin.app 'unsafe-inline';" +
  " img-src 'self' tiktools-plugin: http://tiktools-plugin.app data:;" +
  " font-src 'self' tiktools-plugin: http://tiktools-plugin.app data:;" +
  " media-src 'self' tiktools-plugin: http://tiktools-plugin.app blob: http://localhost:* http://127.0.0.1:*;" +
  " connect-src 'none'";

const RESOURCE_DIRECTIVES = new Set(['script-src', 'style-src', 'img-src', 'font-src', 'media-src']);
const HEADER_ONLY_DIRECTIVES = new Set(['frame-ancestors', 'frame-src']);

function parsePolicy(policy: string): Map<string, string[]> {
  const directives = new Map<string, string[]>();
  for (const part of policy.split(';')) {
    const tokens = part.trim().split(/\s+/).filter(Boolean);
    if (tokens.length) directives.set(tokens[0], tokens.slice(1));
  }
  return directives;
}

/** Semantic equality: same directives with the same source tokens in any order. */
export function policiesEqual(a: string, b: string): boolean {
  const left = parsePolicy(a);
  const right = parsePolicy(b);
  if (left.size !== right.size) return false;
  for (const [directive, tokens] of left) {
    const other = right.get(directive);
    if (!other) return false;
    if (JSON.stringify([...tokens].sort()) !== JSON.stringify([...other].sort())) return false;
  }
  return true;
}

/**
 * Derives the meta content a plugin document must carry from the host's
 * served header policy. Returns a human-readable diff when they disagree.
 */
export function metaDriftFromHost(hostPolicy: string, meta: string): string | null {
  const host = parsePolicy(hostPolicy);
  const ours = parsePolicy(meta);
  const problems: string[] = [];
  for (const [directive, tokens] of host) {
    if (HEADER_ONLY_DIRECTIVES.has(directive)) continue;
    const expected = RESOURCE_DIRECTIVES.has(directive) ? ["'self'", ...tokens] : tokens;
    const actual = ours.get(directive) ?? [];
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
      problems.push(`${directive}: host ${JSON.stringify(tokens)} → meta should be ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
  }
  for (const directive of ours.keys()) {
    if (!host.has(directive)) problems.push(`${directive}: present in meta but not in the host policy`);
  }
  return problems.length ? problems.join('\n') : null;
}
