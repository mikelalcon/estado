/**
 * Safe, zero-HTML Markdown AST parser for Estado chat & entity surfaces.
 *
 * Designed for pure-React rendering (never uses `dangerouslySetInnerHTML`):
 * - Block nodes: headings (#/##/###), fenced code blocks (with language tag),
 *   unordered (- / *) & ordered (1.) lists, blockquotes (>), horizontal rules,
 *   and paragraphs (preserving single newlines as line breaks).
 * - Inline nodes: inline code pills (`...`), bold (**...**), italic (*...*),
 *   strikethrough (~~...~~), safe http:/https: links ([label](url) & bare URLs),
 *   and highlighted @mentions (e.g. @maya/agy-hare, @coordinator).
 */

export type InlineNode =
  | { type: "text"; text: string }
  | { type: "code"; text: string }
  | { type: "bold"; children: InlineNode[] }
  | { type: "italic"; children: InlineNode[] }
  | { type: "strike"; children: InlineNode[] }
  | { type: "link"; href: string; children: InlineNode[] }
  | { type: "mention"; handle: string; raw: string }
  | { type: "question_ref"; num: number; raw: string }
  | { type: "artifact_ref"; num: number; raw: string }
  | { type: "line_break" };

export type BlockNode =
  | { type: "heading"; level: 1 | 2 | 3; children: InlineNode[] }
  | { type: "code_block"; lang: string; code: string }
  | { type: "blockquote"; children: BlockNode[] }
  | { type: "list"; ordered: boolean; start: number; items: InlineNode[][] }
  | { type: "hr" }
  | { type: "paragraph"; children: InlineNode[] };

const MAX_NESTING_DEPTH = 8;

const FENCE_OPEN_RE = /^[ ]{0,3}(`{3,}|~{3,})(.*)$/;
const HEADING_RE = /^[ ]{0,3}(#{1,3})[ \t]+(.+?)(?:[ \t]+#+[ \t]*)?$/;
const BLOCKQUOTE_RE = /^[ ]{0,3}>[ ]?(.*)$/;
const UNORDERED_ITEM_RE = /^[ ]{0,3}[-*][ \t]+(.*)$/;
const ORDERED_ITEM_RE = /^[ ]{0,3}(\d+)\.[ \t]+(.*)$/;
const HR_RE = /^[ ]{0,3}(?:(?:-[ ]*){3,}|(?:\*[ ]*){3,}|(?:_[ ]*){3,})$/;

const MENTION_RE = /^@([a-zA-Z0-9_-]+(?:\/[a-zA-Z0-9_-]+)?)/;
const QUESTION_REF_RE = /^Q(\d+)(?![a-zA-Z0-9_])/;
const ARTIFACT_REF_RE = /^A([1-9]\d*)(?![a-zA-Z0-9_])/;
const BARE_URL_RE = /^https?:\/\/[^\s<>"'`]+/;

/**
 * Strictly validates that a URL uses `http:` or `https:` with no control chars
 * or obfuscated protocols. Returns the normalized safe URL or `null`.
 */
export function sanitizeHttpUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  // Reject ASCII control characters anywhere in the raw URL (blocks java\tscript: etc.)
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return null;
  }
  if (!/^https?:\/\//i.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return null;
    }
    if (!parsed.hostname) return null;
    return trimmed;
  } catch {
    return null;
  }
}

function isBlockBoundary(line: string): boolean {
  if (line.trim().length === 0) return true;
  if (FENCE_OPEN_RE.test(line)) return true;
  if (HEADING_RE.test(line)) return true;
  if (BLOCKQUOTE_RE.test(line)) return true;
  if (UNORDERED_ITEM_RE.test(line)) return true;
  if (ORDERED_ITEM_RE.test(line)) return true;
  if (HR_RE.test(line)) return true;
  return false;
}

/**
 * Parse a Markdown string into a structured array of block AST nodes.
 */
export function parseMarkdown(input: string, depth = 0): BlockNode[] {
  if (!input) return [];
  const normalized = input.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  const blocks: BlockNode[] = [];

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];

    // Skip blank lines
    if (line.trim().length === 0) {
      i += 1;
      continue;
    }

    // 1. Fenced code block (```lang ... ``` or ~~~lang ... ~~~)
    const fenceMatch = line.match(FENCE_OPEN_RE);
    if (fenceMatch) {
      const fenceSeq = fenceMatch[1];
      const fenceChar = fenceSeq[0];
      const fenceLen = fenceSeq.length;
      const info = fenceMatch[2].trim();
      // For backtick fences, CommonMark forbids backticks in the info string
      const validFence = !(fenceChar === "`" && info.includes("`"));
      if (validFence) {
        const lang = info.split(/\s+/)[0] ?? "";
        const codeLines: string[] = [];
        i += 1;
        while (i < lines.length) {
          const closing = lines[i].match(/^[ ]{0,3}(`{3,}|~{3,})[ \t]*$/);
          if (
            closing &&
            closing[1][0] === fenceChar &&
            closing[1].length >= fenceLen
          ) {
            i += 1;
            break;
          }
          codeLines.push(lines[i]);
          i += 1;
        }
        blocks.push({
          type: "code_block",
          lang,
          code: codeLines.join("\n"),
        });
        continue;
      }
    }

    // 2. Headings (#, ##, ###) — note `#120` has no space and stays a paragraph
    const headingMatch = line.match(HEADING_RE);
    if (headingMatch) {
      const level = headingMatch[1].length as 1 | 2 | 3;
      blocks.push({
        type: "heading",
        level,
        children: parseInline(headingMatch[2]),
      });
      i += 1;
      continue;
    }

    // 3. Horizontal rule (---, ***, ___)
    if (HR_RE.test(line)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    // 4. Blockquote (> ...)
    if (BLOCKQUOTE_RE.test(line) && depth < MAX_NESTING_DEPTH) {
      const quoteLines: string[] = [];
      while (i < lines.length) {
        const qMatch = lines[i].match(BLOCKQUOTE_RE);
        if (!qMatch) break;
        quoteLines.push(qMatch[1]);
        i += 1;
      }
      blocks.push({
        type: "blockquote",
        children: parseMarkdown(quoteLines.join("\n"), depth + 1),
      });
      continue;
    }

    // 5. Unordered list (- item or * item)
    if (UNORDERED_ITEM_RE.test(line)) {
      const items: InlineNode[][] = [];
      while (i < lines.length) {
        const uMatch = lines[i].match(UNORDERED_ITEM_RE);
        if (!uMatch) break;
        items.push(parseInline(uMatch[1]));
        i += 1;
      }
      blocks.push({ type: "list", ordered: false, start: 1, items });
      continue;
    }

    // 6. Ordered list (1. item)
    const orderedFirst = line.match(ORDERED_ITEM_RE);
    if (orderedFirst) {
      const start = Math.max(1, Number.parseInt(orderedFirst[1], 10) || 1);
      const items: InlineNode[][] = [];
      while (i < lines.length) {
        const oMatch = lines[i].match(ORDERED_ITEM_RE);
        if (!oMatch) break;
        items.push(parseInline(oMatch[2]));
        i += 1;
      }
      blocks.push({ type: "list", ordered: true, start, items });
      continue;
    }

    // 7. Paragraph (consume consecutive non-boundary lines, keeping line breaks)
    const paraLines: string[] = [line];
    i += 1;
    while (i < lines.length && !isBlockBoundary(lines[i])) {
      paraLines.push(lines[i]);
      i += 1;
    }

    const children: InlineNode[] = [];
    for (let li = 0; li < paraLines.length; li += 1) {
      if (li > 0) {
        children.push({ type: "line_break" });
      }
      pushInlineNodes(children, parseInline(paraLines[li]));
    }
    blocks.push({ type: "paragraph", children });
  }

  return blocks;
}

function pushText(nodes: InlineNode[], text: string): void {
  if (!text) return;
  const last = nodes[nodes.length - 1];
  if (last && last.type === "text") {
    last.text += text;
  } else {
    nodes.push({ type: "text", text });
  }
}

function pushInlineNodes(target: InlineNode[], incoming: InlineNode[]): void {
  for (const node of incoming) {
    if (node.type === "text") {
      pushText(target, node.text);
    } else {
      target.push(node);
    }
  }
}

function findMatchingBracket(text: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "\\" && i + 1 < text.length) {
      i += 1;
      continue;
    }
    if (ch === "`") {
      // Skip inline code span inside link label
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingTicks(text, i + ticks, ticks);
      if (close !== -1) {
        i = close + ticks - 1;
        continue;
      }
    }
    if (ch === "[") depth += 1;
    else if (ch === "]") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function findMatchingParen(text: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "\\" && i + 1 < text.length) {
      i += 1;
      continue;
    }
    if (ch === "(") depth += 1;
    else if (ch === ")") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function findClosingTicks(text: string, fromIdx: number, count: number): number {
  let i = fromIdx;
  while (i < text.length) {
    if (text[i] === "`") {
      let run = 1;
      while (i + run < text.length && text[i + run] === "`") run += 1;
      if (run === count) return i;
      i += run;
    } else {
      i += 1;
    }
  }
  return -1;
}

function findClosingDelimiter(
  text: string,
  fromIdx: number,
  delim: "**" | "~~",
): number {
  let i = fromIdx;
  while (i + 1 < text.length) {
    if (text[i] === "\\" && i + 1 < text.length) {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingTicks(text, i + ticks, ticks);
      if (close !== -1) {
        i = close + ticks;
        continue;
      }
    }
    if (text[i] === delim[0] && text[i + 1] === delim[1]) {
      // Handle `***bold italic***`: if followed by a 3rd `*`, shift closing `**` right by 1
      if (
        delim === "**" &&
        i + 2 < text.length &&
        text[i + 2] === "*" &&
        (i + 3 >= text.length || text[i + 3] !== "*")
      ) {
        return i + 1;
      }
      return i;
    }
    i += 1;
  }
  return -1;
}

function findClosingItalicStar(text: string, fromIdx: number): number {
  let i = fromIdx;
  while (i < text.length) {
    if (text[i] === "\\" && i + 1 < text.length) {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingTicks(text, i + ticks, ticks);
      if (close !== -1) {
        i = close + ticks;
        continue;
      }
    }
    if (text[i] === "*") {
      // Skip `**` bold markers inside italic
      if (i + 1 < text.length && text[i + 1] === "*") {
        i += 2;
        continue;
      }
      // Require non-whitespace before closing `*`
      if (i > fromIdx && !/\s/.test(text[i - 1])) {
        return i;
      }
    }
    i += 1;
  }
  return -1;
}

function trimBareUrlTrailingPunct(rawUrl: string): string {
  let end = rawUrl.length;
  while (end > 0) {
    const ch = rawUrl[end - 1];
    if (ch === "." || ch === "," || ch === ";" || ch === ":" || ch === "!" || ch === "?") {
      end -= 1;
      continue;
    }
    if (ch === ")") {
      const sub = rawUrl.slice(0, end);
      const opens = (sub.match(/\(/g) ?? []).length;
      const closes = (sub.match(/\)/g) ?? []).length;
      if (closes > opens) {
        end -= 1;
        continue;
      }
    }
    if (ch === "]") {
      const sub = rawUrl.slice(0, end);
      const opens = (sub.match(/\[/g) ?? []).length;
      const closes = (sub.match(/\]/g) ?? []).length;
      if (closes > opens) {
        end -= 1;
        continue;
      }
    }
    break;
  }
  return rawUrl.slice(0, end);
}

interface ParseInlineOptions {
  depth?: number;
  allowLinks?: boolean;
}

/**
 * Parse inline Markdown formatting into AST nodes.
 */
export function parseInline(
  text: string,
  opts: ParseInlineOptions = {},
): InlineNode[] {
  const depth = opts.depth ?? 0;
  const allowLinks = opts.allowLinks ?? true;
  if (!text) return [];
  if (depth >= MAX_NESTING_DEPTH) {
    return [{ type: "text", text }];
  }

  const nodes: InlineNode[] = [];
  let i = 0;

  while (i < text.length) {
    const ch = text[i];

    // 1. Backslash escape for punctuation
    if (
      ch === "\\" &&
      i + 1 < text.length &&
      /[\\`*_{}[\]()#+\-.!~|>]/.test(text[i + 1])
    ) {
      pushText(nodes, text[i + 1]);
      i += 2;
      continue;
    }

    // 2. Inline code (`...` or ``...``)
    if (ch === "`") {
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingTicks(text, i + ticks, ticks);
      if (close !== -1) {
        let content = text.slice(i + ticks, close);
        // Strip single padding space on both ends if non-blank (CommonMark convention)
        if (
          content.length >= 2 &&
          content.startsWith(" ") &&
          content.endsWith(" ") &&
          content.trim().length > 0
        ) {
          content = content.slice(1, -1);
        }
        nodes.push({ type: "code", text: content });
        i = close + ticks;
        continue;
      }
      pushText(nodes, text.slice(i, i + ticks));
      i += ticks;
      continue;
    }

    // 3. Inline link: [label](url) — strictly http: / https: only
    if (ch === "[" && allowLinks) {
      const closeBracket = findMatchingBracket(text, i);
      if (
        closeBracket !== -1 &&
        closeBracket + 1 < text.length &&
        text[closeBracket + 1] === "("
      ) {
        const closeParen = findMatchingParen(text, closeBracket + 1);
        if (closeParen !== -1) {
          const label = text.slice(i + 1, closeBracket);
          const rawUrl = text.slice(closeBracket + 2, closeParen);
          const safeHref = sanitizeHttpUrl(rawUrl);
          const labelNodes = parseInline(label, {
            depth: depth + 1,
            allowLinks: false,
          });
          if (safeHref) {
            nodes.push({
              type: "link",
              href: safeHref,
              children:
                labelNodes.length > 0
                  ? labelNodes
                  : [{ type: "text", text: safeHref }],
            });
          } else {
            // Unsafe protocol (javascript:, data:, file:, etc.) -> render label safely as inert text
            pushInlineNodes(
              nodes,
              labelNodes.length > 0 ? labelNodes : [{ type: "text", text: label }],
            );
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    // 4. Bare http(s) URL
    if (allowLinks && (ch === "h" || ch === "H")) {
      const prev = i > 0 ? text[i - 1] : "";
      if (!prev || /[\s([{"']/.test(prev)) {
        const match = text.slice(i).match(BARE_URL_RE);
        if (match) {
          const cleaned = trimBareUrlTrailingPunct(match[0]);
          const safeHref = sanitizeHttpUrl(cleaned);
          if (safeHref) {
            nodes.push({
              type: "link",
              href: safeHref,
              children: [{ type: "text", text: cleaned }],
            });
            i += cleaned.length;
            continue;
          }
        }
      }
    }

    // 5. Bold (**...**)
    if (ch === "*" && i + 1 < text.length && text[i + 1] === "*") {
      const close = findClosingDelimiter(text, i + 2, "**");
      if (close !== -1 && close > i + 2) {
        const inner = text.slice(i + 2, close);
        if (inner.trim().length > 0) {
          nodes.push({
            type: "bold",
            children: parseInline(inner, { depth: depth + 1, allowLinks }),
          });
          i = close + 2;
          continue;
        }
      }
    }

    // 6. Strikethrough (~~...~~)
    if (ch === "~" && i + 1 < text.length && text[i + 1] === "~") {
      const close = findClosingDelimiter(text, i + 2, "~~");
      if (close !== -1 && close > i + 2) {
        const inner = text.slice(i + 2, close);
        if (inner.trim().length > 0) {
          nodes.push({
            type: "strike",
            children: parseInline(inner, { depth: depth + 1, allowLinks }),
          });
          i = close + 2;
          continue;
        }
      }
    }

    // 7. Italic (*...*) — requires non-space immediately after opening `*`
    if (
      ch === "*" &&
      i + 1 < text.length &&
      text[i + 1] !== "*" &&
      !/\s/.test(text[i + 1])
    ) {
      const close = findClosingItalicStar(text, i + 1);
      if (close !== -1 && close > i + 1) {
        const inner = text.slice(i + 1, close);
        nodes.push({
          type: "italic",
          children: parseInline(inner, { depth: depth + 1, allowLinks }),
        });
        i = close + 1;
        continue;
      }
    }

    // 8. Highlighted @mention (must not be preceded by identifier char so emails stay plain)
    if (ch === "@") {
      const prev = i > 0 ? text[i - 1] : "";
      if (!prev || !/[a-zA-Z0-9._+-]/.test(prev)) {
        const m = text.slice(i).match(MENTION_RE);
        if (m) {
          nodes.push({
            type: "mention",
            handle: m[1],
            raw: m[0],
          });
          i += m[0].length;
          continue;
        }
      }
    }

    // 9. Tracked Question reference (`Q11`, `Q4`) when not embedded inside an identifier/URL
    if (ch === "Q") {
      const prev = i > 0 ? text[i - 1] : "";
      if (!prev || !/[a-zA-Z0-9._/+-]/.test(prev)) {
        const m = text.slice(i).match(QUESTION_REF_RE);
        if (m) {
          const num = Number.parseInt(m[1], 10);
          if (Number.isFinite(num) && num > 0) {
            nodes.push({
              type: "question_ref",
              num,
              raw: m[0],
            });
            i += m[0].length;
            continue;
          }
        }
      }
    }

    // 10. Tracked Artifact reference (`A1`, `A12`) when not embedded inside an identifier/URL
    if (ch === "A") {
      const prev = i > 0 ? text[i - 1] : "";
      if (!prev || !/[a-zA-Z0-9._/+-]/.test(prev)) {
        const m = text.slice(i).match(ARTIFACT_REF_RE);
        if (m) {
          const num = Number.parseInt(m[1], 10);
          if (Number.isFinite(num) && num > 0) {
            nodes.push({
              type: "artifact_ref",
              num,
              raw: m[0],
            });
            i += m[0].length;
            continue;
          }
        }
      }
    }

    // Default: plain character
    pushText(nodes, ch);
    i += 1;
  }

  return nodes;
}
