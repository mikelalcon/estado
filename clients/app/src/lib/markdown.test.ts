import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { parseInline, parseMarkdown, sanitizeHttpUrl } from "./markdown.ts";

describe("sanitizeHttpUrl", () => {
  it("allows valid http and https URLs", () => {
    assert.equal(
      sanitizeHttpUrl("https://estado.dev/docs?tab=1#top"),
      "https://estado.dev/docs?tab=1#top",
    );
    assert.equal(
      sanitizeHttpUrl("http://127.0.0.1:7421/projects/estado"),
      "http://127.0.0.1:7421/projects/estado",
    );
    assert.equal(
      sanitizeHttpUrl("  https://example.com/a(b)  "),
      "https://example.com/a(b)",
    );
  });

  it("rejects dangerous or non-http(s) URLs", () => {
    assert.equal(sanitizeHttpUrl("javascript:alert(1)"), null);
    assert.equal(sanitizeHttpUrl("JaVaScRiPt:alert(1)"), null);
    assert.equal(sanitizeHttpUrl("java\tscript:alert(1)"), null);
    assert.equal(sanitizeHttpUrl("data:text/html,<script>alert(1)</script>"), null);
    assert.equal(sanitizeHttpUrl("vbscript:msgbox(1)"), null);
    assert.equal(sanitizeHttpUrl("file:///etc/passwd"), null);
    assert.equal(sanitizeHttpUrl("mailto:test@example.com"), null);
    assert.equal(sanitizeHttpUrl("//evil.example.com/x"), null);
    assert.equal(sanitizeHttpUrl("/relative/path"), null);
    assert.equal(sanitizeHttpUrl(""), null);
  });
});

describe("parseInline", () => {
  it("parses inline code pills without formatting inside", () => {
    assert.deepEqual(parseInline("Run `ssh test` or ``use `ticks` inside`` now"), [
      { type: "text", text: "Run " },
      { type: "code", text: "ssh test" },
      { type: "text", text: " or " },
      { type: "code", text: "use `ticks` inside" },
      { type: "text", text: " now" },
    ]);

    // Mentions and bold inside inline code stay literal
    assert.deepEqual(parseInline("`**not bold** @maya/agy-hare`"), [
      { type: "code", text: "**not bold** @maya/agy-hare" },
    ]);
  });

  it("parses bold, italic, bold+italic, and strikethrough", () => {
    assert.deepEqual(
      parseInline("**bold**, *italic*, ~~strike~~, and ***both***"),
      [
        { type: "bold", children: [{ type: "text", text: "bold" }] },
        { type: "text", text: ", " },
        { type: "italic", children: [{ type: "text", text: "italic" }] },
        { type: "text", text: ", " },
        { type: "strike", children: [{ type: "text", text: "strike" }] },
        { type: "text", text: ", and " },
        {
          type: "bold",
          children: [
            { type: "italic", children: [{ type: "text", text: "both" }] },
          ],
        },
      ],
    );

    // Nested inline code inside bold
    assert.deepEqual(parseInline("**run `cargo test` now**"), [
      {
        type: "bold",
        children: [
          { type: "text", text: "run " },
          { type: "code", text: "cargo test" },
          { type: "text", text: " now" },
        ],
      },
    ]);
  });

  it("preserves snake_case identifiers and spaced asterisks as plain text", () => {
    assert.deepEqual(parseInline("owner_principal_id and 2 * 3 * 4"), [
      { type: "text", text: "owner_principal_id and 2 * 3 * 4" },
    ]);
  });

  it("parses safe http(s) inline links and bare URLs while neutralizing unsafe schemes", () => {
    assert.deepEqual(
      parseInline(
        "See [Estado **Docs**](https://example.com/Rust_(lang)) and https://estado.dev/ui.",
      ),
      [
        { type: "text", text: "See " },
        {
          type: "link",
          href: "https://example.com/Rust_(lang)",
          children: [
            { type: "text", text: "Estado " },
            { type: "bold", children: [{ type: "text", text: "Docs" }] },
          ],
        },
        { type: "text", text: " and " },
        {
          type: "link",
          href: "https://estado.dev/ui",
          children: [{ type: "text", text: "https://estado.dev/ui" }],
        },
        { type: "text", text: "." },
      ],
    );

    // Unsafe link protocols are degraded to plain text (no link node!)
    const xss = parseInline(
      "[click](javascript:alert(1)) [img](data:text/html,hi) [local](file:///etc/passwd)",
    );
    assert.equal(
      xss.some((n) => n.type === "link"),
      false,
    );
    assert.deepEqual(xss, [{ type: "text", text: "click img local" }]);
  });

  it("highlights @mentions including owner/agent handles without matching emails", () => {
    assert.deepEqual(
      parseInline("Hey @maya/agy-owl and @coordinator, mail dev@example.com!"),
      [
        { type: "text", text: "Hey " },
        { type: "mention", handle: "maya/agy-owl", raw: "@maya/agy-owl" },
        { type: "text", text: " and " },
        { type: "mention", handle: "coordinator", raw: "@coordinator" },
        { type: "text", text: ", mail dev@example.com!" },
      ],
    );
  });

  it("parses standalone Q# question refs without matching identifiers, code, or URLs", () => {
    assert.deepEqual(
      parseInline("Waiting on Q11 (also Q4) and `Q9` not fooQ12 or https://example.com/Q7."),
      [
        { type: "text", text: "Waiting on " },
        { type: "question_ref", num: 11, raw: "Q11" },
        { type: "text", text: " (also " },
        { type: "question_ref", num: 4, raw: "Q4" },
        { type: "text", text: ") and " },
        { type: "code", text: "Q9" },
        { type: "text", text: " not fooQ12 or " },
        {
          type: "link",
          href: "https://example.com/Q7",
          children: [{ type: "text", text: "https://example.com/Q7" }],
        },
        { type: "text", text: "." },
      ],
    );
  });

  it("parses standalone A# artifact refs without matching A0, identifiers, code, or URLs", () => {
    assert.deepEqual(
      parseInline("See A12 (and A3), not A0, `A9`, fooA5, or https://example.com/A7."),
      [
        { type: "text", text: "See " },
        { type: "artifact_ref", num: 12, raw: "A12" },
        { type: "text", text: " (and " },
        { type: "artifact_ref", num: 3, raw: "A3" },
        { type: "text", text: "), not A0, " },
        { type: "code", text: "A9" },
        { type: "text", text: ", fooA5, or " },
        {
          type: "link",
          href: "https://example.com/A7",
          children: [{ type: "text", text: "https://example.com/A7" }],
        },
        { type: "text", text: "." },
      ],
    );
  });

  it("keeps raw HTML payloads as plain text nodes and handles backslash escapes", () => {
    assert.deepEqual(parseInline('<script>alert("xss")</script>'), [
      { type: "text", text: '<script>alert("xss")</script>' },
    ]);
    assert.deepEqual(parseInline("\\*literal\\* and \\`ticks\\`"), [
      { type: "text", text: "*literal* and `ticks`" },
    ]);
  });
});

describe("parseMarkdown", () => {
  it("parses fenced code blocks with language tags and preserves contents verbatim", () => {
    const md = [
      "Before:",
      "```rust",
      "fn main() {",
      '    println!("**not bold** @maya/agy-hare <script>");',
      "}",
      "```",
      "After.",
    ].join("\n");

    assert.deepEqual(parseMarkdown(md), [
      { type: "paragraph", children: [{ type: "text", text: "Before:" }] },
      {
        type: "code_block",
        lang: "rust",
        code: 'fn main() {\n    println!("**not bold** @maya/agy-hare <script>");\n}',
      },
      { type: "paragraph", children: [{ type: "text", text: "After." }] },
    ]);
  });

  it("gracefully closes unclosed fenced code blocks at EOF", () => {
    const md = "```bash\nssh test\necho ok";
    assert.deepEqual(parseMarkdown(md), [
      { type: "code_block", lang: "bash", code: "ssh test\necho ok" },
    ]);
  });

  it("parses headings (# / ## / ###) without treating #120 task refs as headings", () => {
    const md = ["# Title", "## Section `A`", "### Details", "#120 is a task ref"].join(
      "\n\n",
    );

    assert.deepEqual(parseMarkdown(md), [
      { type: "heading", level: 1, children: [{ type: "text", text: "Title" }] },
      {
        type: "heading",
        level: 2,
        children: [
          { type: "text", text: "Section " },
          { type: "code", text: "A" },
        ],
      },
      { type: "heading", level: 3, children: [{ type: "text", text: "Details" }] },
      {
        type: "paragraph",
        children: [{ type: "text", text: "#120 is a task ref" }],
      },
    ]);
  });

  it("parses bullet lists (- / *), numbered lists, and blockquotes", () => {
    const md = [
      "- First **item**",
      "* Second `code`",
      "",
      "1. Step one",
      "2. Step two @maya/agy-hare",
      "",
      "> Quoted line 1",
      "> Quoted *line 2*",
    ].join("\n");

    assert.deepEqual(parseMarkdown(md), [
      {
        type: "list",
        ordered: false,
        start: 1,
        items: [
          [
            { type: "text", text: "First " },
            { type: "bold", children: [{ type: "text", text: "item" }] },
          ],
          [
            { type: "text", text: "Second " },
            { type: "code", text: "code" },
          ],
        ],
      },
      {
        type: "list",
        ordered: true,
        start: 1,
        items: [
          [{ type: "text", text: "Step one" }],
          [
            { type: "text", text: "Step two " },
            { type: "mention", handle: "maya/agy-hare", raw: "@maya/agy-hare" },
          ],
        ],
      },
      {
        type: "blockquote",
        children: [
          {
            type: "paragraph",
            children: [
              { type: "text", text: "Quoted line 1" },
              { type: "line_break" },
              { type: "text", text: "Quoted " },
              { type: "italic", children: [{ type: "text", text: "line 2" }] },
            ],
          },
        ],
      },
    ]);
  });

  it("preserves single line breaks inside paragraphs and separates on blank lines", () => {
    const md = "Line one\nLine two\n\nSecond paragraph";
    assert.deepEqual(parseMarkdown(md), [
      {
        type: "paragraph",
        children: [
          { type: "text", text: "Line one" },
          { type: "line_break" },
          { type: "text", text: "Line two" },
        ],
      },
      {
        type: "paragraph",
        children: [{ type: "text", text: "Second paragraph" }],
      },
    ]);
  });
});
