import {
  Fragment,
  createContext,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Check, Copy, GitFork } from "lucide-react";
import {
  parseMarkdown,
  sanitizeHttpUrl,
  type BlockNode,
  type InlineNode,
} from "../lib/markdown";

export const QuestionLinkContext = createContext<
  ((questionNum: number) => void) | null
>(null);

export const ArtifactLinkContext = createContext<
  ((artifactNum: number) => void) | null
>(null);

export interface MarkdownTextProps {
  text: string;
  className?: string;
  compact?: boolean;
}

function copyTextToClipboard(value: string): Promise<boolean> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    return navigator.clipboard
      .writeText(value)
      .then(() => true)
      .catch(() => fallbackCopy(value));
  }
  return Promise.resolve(fallbackCopy(value));
}

function fallbackCopy(value: string): boolean {
  if (typeof document === "undefined") return false;
  try {
    const textarea = document.createElement("textarea");
    textarea.value = value;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    textarea.style.pointerEvents = "none";
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(textarea);
    return ok;
  } catch {
    return false;
  }
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
      }
    };
  }, []);

  const handleCopy = async () => {
    const ok = await copyTextToClipboard(code);
    if (!ok) return;
    setCopied(true);
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
    }
    timerRef.current = setTimeout(() => {
      setCopied(false);
      timerRef.current = null;
    }, 1800);
  };

  const isMermaid = lang.trim().toLowerCase() === "mermaid";

  return (
    <div
      className={`my-1.5 overflow-hidden rounded-md border ${
        isMermaid
          ? "border-indigo-500/35 bg-indigo-950/20"
          : "border-zinc-800/90 bg-zinc-950/90"
      }`}
    >
      <div
        className={`flex items-center justify-between border-b px-2.5 py-1 ${
          isMermaid
            ? "border-indigo-500/25 bg-indigo-950/40"
            : "border-zinc-800/80 bg-zinc-900/75"
        }`}
      >
        {isMermaid ? (
          <span className="inline-flex items-center gap-1.5 font-mono text-[10px] font-medium uppercase tracking-wider text-indigo-300">
            <GitFork className="h-3 w-3 text-indigo-400" />
            Mermaid Diagram
          </span>
        ) : (
          <span className="font-mono text-[10px] font-medium uppercase tracking-wider text-zinc-400">
            {lang || "code"}
          </span>
        )}
        <button
          type="button"
          onClick={() => void handleCopy()}
          className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950/80 px-1.5 py-0.5 text-[10px] font-medium text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
          title={isMermaid ? "Copy Mermaid diagram source" : "Copy code"}
        >
          {copied ? (
            <>
              <Check className="h-2.5 w-2.5 text-emerald-400" />
              <span className="text-emerald-300">Copied</span>
            </>
          ) : (
            <>
              <Copy className="h-2.5 w-2.5 text-zinc-400" />
              <span>Copy</span>
            </>
          )}
        </button>
      </div>
      <pre className="overflow-x-auto px-3 py-2 font-mono text-[11px] leading-relaxed text-zinc-200">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function renderInlineNodes(
  nodes: InlineNode[],
  keyPrefix: string,
  onOpenQuestion: ((questionNum: number) => void) | null,
  onOpenArtifact: ((artifactNum: number) => void) | null,
) {
  return nodes.map((node, idx) => {
    const key = `${keyPrefix}-${idx}`;
    switch (node.type) {
      case "text":
        return <Fragment key={key}>{node.text}</Fragment>;
      case "line_break":
        return <br key={key} />;
      case "code":
        return (
          <code
            key={key}
            className="mx-0.5 rounded border border-zinc-700/75 bg-zinc-900/95 px-1.5 py-0.5 font-mono text-[11px] text-amber-200/95 break-words"
          >
            {node.text}
          </code>
        );
      case "bold":
        return (
          <strong key={key} className="font-semibold">
            {renderInlineNodes(node.children, key, onOpenQuestion, onOpenArtifact)}
          </strong>
        );
      case "italic":
        return (
          <em key={key} className="italic">
            {renderInlineNodes(node.children, key, onOpenQuestion, onOpenArtifact)}
          </em>
        );
      case "strike":
        return (
          <del key={key} className="line-through opacity-75">
            {renderInlineNodes(node.children, key, onOpenQuestion, onOpenArtifact)}
          </del>
        );
      case "link": {
        const safeHref = sanitizeHttpUrl(node.href);
        if (!safeHref) {
          return (
            <Fragment key={key}>
              {renderInlineNodes(node.children, key, onOpenQuestion, onOpenArtifact)}
            </Fragment>
          );
        }
        return (
          <a
            key={key}
            href={safeHref}
            target="_blank"
            rel="noopener noreferrer"
            className="break-all text-indigo-300 underline decoration-indigo-400/60 underline-offset-2 transition hover:text-indigo-200 hover:decoration-indigo-300"
          >
            {renderInlineNodes(node.children, key, onOpenQuestion, onOpenArtifact)}
          </a>
        );
      }
      case "mention":
        return (
          <span
            key={key}
            className="inline-flex items-center rounded border border-indigo-400/35 bg-indigo-500/15 px-1 font-mono text-[11px] font-medium text-indigo-200"
          >
            {node.raw}
          </span>
        );
      case "question_ref":
        if (onOpenQuestion) {
          return (
            <button
              key={key}
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onOpenQuestion(node.num);
              }}
              title={`Open ${node.raw}`}
              className="mx-0.5 inline-flex items-center rounded border border-indigo-500/40 bg-indigo-500/15 px-1.5 py-0.2 font-mono text-[11px] font-medium text-indigo-300 underline decoration-indigo-400/50 underline-offset-2 transition hover:border-indigo-400 hover:bg-indigo-500/25 hover:text-indigo-200"
            >
              {node.raw}
            </button>
          );
        }
        return (
          <span
            key={key}
            className="mx-0.5 inline-flex items-center rounded border border-indigo-500/30 bg-indigo-500/10 px-1 font-mono text-[11px] font-medium text-indigo-300"
          >
            {node.raw}
          </span>
        );
      case "artifact_ref":
        if (onOpenArtifact) {
          return (
            <button
              key={key}
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onOpenArtifact(node.num);
              }}
              title={`Open ${node.raw}`}
              className="mx-0.5 inline-flex items-center rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.2 font-mono text-[11px] font-medium text-emerald-300 underline decoration-emerald-400/50 underline-offset-2 transition hover:border-emerald-400 hover:bg-emerald-500/25 hover:text-emerald-200"
            >
              {node.raw}
            </button>
          );
        }
        return (
          <span
            key={key}
            className="mx-0.5 inline-flex items-center rounded border border-emerald-500/30 bg-emerald-500/10 px-1 font-mono text-[11px] font-medium text-emerald-300"
          >
            {node.raw}
          </span>
        );
    }
  });
}

function renderBlockNodes(
  blocks: BlockNode[],
  keyPrefix: string,
  onOpenQuestion: ((questionNum: number) => void) | null,
  onOpenArtifact: ((artifactNum: number) => void) | null,
) {
  return blocks.map((block, idx) => {
    const key = `${keyPrefix}-b${idx}`;
    switch (block.type) {
      case "heading": {
        const content = renderInlineNodes(
          block.children,
          key,
          onOpenQuestion,
          onOpenArtifact,
        );
        if (block.level === 1) {
          return (
            <h1
              key={key}
              className="text-sm font-semibold tracking-tight text-zinc-100"
            >
              {content}
            </h1>
          );
        }
        if (block.level === 2) {
          return (
            <h2 key={key} className="text-[13px] font-semibold text-zinc-100">
              {content}
            </h2>
          );
        }
        return (
          <h3
            key={key}
            className="text-xs font-semibold tracking-wide text-zinc-200"
          >
            {content}
          </h3>
        );
      }
      case "code_block":
        return <CodeBlock key={key} lang={block.lang} code={block.code} />;
      case "blockquote":
        return (
          <blockquote
            key={key}
            className="space-y-1 border-l-2 border-zinc-600/80 pl-2.5 text-zinc-300/90"
          >
            {renderBlockNodes(block.children, key, onOpenQuestion, onOpenArtifact)}
          </blockquote>
        );
      case "list":
        if (block.ordered) {
          return (
            <ol
              key={key}
              start={block.start !== 1 ? block.start : undefined}
              className="list-decimal space-y-0.5 pl-4 marker:text-zinc-500"
            >
              {block.items.map((item, itemIdx) => (
                <li key={`${key}-li${itemIdx}`} className="break-words pl-0.5">
                  {renderInlineNodes(
                    item,
                    `${key}-li${itemIdx}`,
                    onOpenQuestion,
                    onOpenArtifact,
                  )}
                </li>
              ))}
            </ol>
          );
        }
        return (
          <ul
            key={key}
            className="list-disc space-y-0.5 pl-4 marker:text-zinc-500"
          >
            {block.items.map((item, itemIdx) => (
              <li key={`${key}-li${itemIdx}`} className="break-words pl-0.5">
                {renderInlineNodes(
                  item,
                  `${key}-li${itemIdx}`,
                  onOpenQuestion,
                  onOpenArtifact,
                )}
              </li>
            ))}
          </ul>
        );
      case "hr":
        return <hr key={key} className="my-2 border-zinc-800/80" />;
      case "paragraph":
        return (
          <p key={key} className="break-words">
            {renderInlineNodes(block.children, key, onOpenQuestion, onOpenArtifact)}
          </p>
        );
    }
  });
}

export function MarkdownText({
  text,
  className = "",
  compact = false,
}: MarkdownTextProps) {
  const onOpenQuestion = useContext(QuestionLinkContext);
  const onOpenArtifact = useContext(ArtifactLinkContext);
  const blocks = useMemo(() => parseMarkdown(text), [text]);
  if (blocks.length === 0) return null;

  return (
    <div
      className={`${
        compact
          ? "space-y-1 text-[11px] leading-relaxed"
          : "space-y-1.5 text-xs leading-relaxed"
      } ${className}`.trim()}
    >
      {renderBlockNodes(blocks, "md", onOpenQuestion, onOpenArtifact)}
    </div>
  );
}
