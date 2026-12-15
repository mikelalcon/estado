#!/usr/bin/env node
/**
 * CI & Build Guardrail (78.1):
 * Scans every generated file in `dist-web/` and FAILS the build if any
 * `@tauri-apps` import or string leaked into the Web PWA bundle.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const distDir = path.resolve(__dirname, "..", "dist-web");

if (!fs.existsSync(distDir)) {
  console.error(`[verify-web-bundle] ERROR: dist-web directory not found at ${distDir}`);
  process.exit(1);
}

const FORBIDDEN_PATTERNS = ["@tauri-apps"];

/** @param {string} dir */
function walk(dir) {
  /** @type {string[]} */
  const files = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...walk(full));
    } else {
      files.push(full);
    }
  }
  return files;
}

const allFiles = walk(distDir);
const jsFiles = allFiles.filter((f) => /\.(m?js|cjs|html|css)$/i.test(f));

if (jsFiles.length === 0) {
  console.error("[verify-web-bundle] ERROR: no JS/HTML/CSS build artifacts found in dist-web/");
  process.exit(1);
}

/** @type {Array<{ file: string; pattern: string }>} */
const violations = [];
let totalBytes = 0;

for (const file of jsFiles) {
  const content = fs.readFileSync(file, "utf8");
  totalBytes += Buffer.byteLength(content, "utf8");
  for (const pattern of FORBIDDEN_PATTERNS) {
    if (content.includes(pattern)) {
      violations.push({
        file: path.relative(distDir, file),
        pattern,
      });
    }
  }
}

if (violations.length > 0) {
  console.error("[verify-web-bundle] FAILED: Forbidden desktop/mobile references leaked into dist-web/:");
  for (const v of violations) {
    console.error(`  - ${v.file}: contains "${v.pattern}"`);
  }
  process.exit(1);
}

const kb = (totalBytes / 1024).toFixed(1);
console.log(
  `[verify-web-bundle] OK: Scanned ${jsFiles.length} files (${kb} KiB) in dist-web/ — 0 @tauri-apps references found.`,
);
