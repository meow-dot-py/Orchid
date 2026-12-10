import { memo, useMemo, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import remarkMath from 'remark-math';
import rehypeKatex from 'rehype-katex';
import hljs from 'highlight.js/lib/core';
import python from 'highlight.js/lib/languages/python';
import javascript from 'highlight.js/lib/languages/javascript';
import typescript from 'highlight.js/lib/languages/typescript';
import json from 'highlight.js/lib/languages/json';
import bash from 'highlight.js/lib/languages/bash';
import powershell from 'highlight.js/lib/languages/powershell';
import sql from 'highlight.js/lib/languages/sql';
import xml from 'highlight.js/lib/languages/xml';
import css from 'highlight.js/lib/languages/css';
import cpp from 'highlight.js/lib/languages/cpp';
import csharp from 'highlight.js/lib/languages/csharp';
import diff from 'highlight.js/lib/languages/diff';
import yaml from 'highlight.js/lib/languages/yaml';
import markdownLang from 'highlight.js/lib/languages/markdown';
import { Check, Copy } from 'lucide-react';
import { api } from '../../api/client';

hljs.registerLanguage('python', python);
hljs.registerLanguage('py', python);
hljs.registerLanguage('javascript', javascript);
hljs.registerLanguage('js', javascript);
hljs.registerLanguage('typescript', typescript);
hljs.registerLanguage('ts', typescript);
hljs.registerLanguage('tsx', typescript);
hljs.registerLanguage('jsx', javascript);
hljs.registerLanguage('json', json);
hljs.registerLanguage('bash', bash);
hljs.registerLanguage('sh', bash);
hljs.registerLanguage('powershell', powershell);
hljs.registerLanguage('ps1', powershell);
hljs.registerLanguage('sql', sql);
hljs.registerLanguage('html', xml);
hljs.registerLanguage('xml', xml);
hljs.registerLanguage('svg', xml);
hljs.registerLanguage('css', css);
hljs.registerLanguage('cpp', cpp);
hljs.registerLanguage('c', cpp);
hljs.registerLanguage('csharp', csharp);
hljs.registerLanguage('cs', csharp);
hljs.registerLanguage('diff', diff);
hljs.registerLanguage('yaml', yaml);
hljs.registerLanguage('yml', yaml);
hljs.registerLanguage('markdown', markdownLang);
hljs.registerLanguage('md', markdownLang);

function normalizeLatexDelimiters(input: string): string {
  // Protect fenced code blocks, inline code, and existing $$...$$ regions first.
  const segments = input.split(/(```[\s\S]*?```|~~~[\s\S]*?~~~|`[^`\n]+`|\$\$[\s\S]*?\$\$)/g);
  return segments
    .map((seg, idx) => {
      if (idx % 2 === 1) {
        // Standalone single-line `$$expr$$` on its own line needs newlines around the
        // fences so `remark-math` renders it in display mode rather than inline.
        if (seg.startsWith('$$') && !seg.includes('\n')) {
          const prev = segments[idx - 1] ?? '';
          const next = segments[idx + 1] ?? '';
          const startsLine = prev === '' || /(?:^|\n)[ \t]{0,3}$/.test(prev);
          const endsLine = next === '' || /^[ \t]*(?:\r?\n|$)/.test(next);
          if (startsLine && endsLine) {
            const inner = seg.slice(2, -2).trim();
            if (inner) return `\n$$\n${inner}\n$$\n`;
          }
        }
        return seg;
      }

      return seg
        // Display math: \[ ... \] -> fenced $$\n...\n$$
        .replace(/\\\[([\s\S]*?)\\\]/g, (_m, inner: string) => `\n$$\n${inner.trim()}\n$$\n`)
        // Inline math: \( ... \) -> $$...$$ (inline under singleDollarTextMath: false)
        .replace(/\\\(([\s\S]*?)\\\)/g, (_m, inner: string) => `$$${inner.trim()}$$`)
        // Pandoc/GitHub single-dollar inline math:
        // - not escaped (`\$`), not `$$`
        // - no whitespace after opening `$` or before closing `$`
        // - single-line only, closing `$` not followed by a digit (avoids `$50 and $80` / `$50-$80`)
        .replace(
          /(?<![\\$])\$(?!\$|\s)((?:\\.|[^$\\\n])+?)(?<!\s)\$(?![$\d])/g,
          (_m, inner: string) => `$$${inner}$$`
        );
    })
    .join('');
}

type MdastNode = {
  type: string;
  value?: string;
  children?: MdastNode[];
};

const HARD_BREAK_CONTAINERS = new Set([
  'paragraph',
  'emphasis',
  'strong',
  'delete',
  'link',
  'heading',
]);

/** Convert single newlines inside phrasing content to `<br />` (user bubbles). */
function remarkHardBreaks() {
  return (tree: MdastNode) => {
    const walk = (node: MdastNode, inPhrasing: boolean) => {
      if (!node.children) return;
      const nextInPhrasing = inPhrasing || HARD_BREAK_CONTAINERS.has(node.type);
      const out: MdastNode[] = [];
      for (const child of node.children) {
        if (nextInPhrasing && child.type === 'text' && child.value?.includes('\n')) {
          const parts = child.value.split(/\r?\n/);
          parts.forEach((part, idx) => {
            if (part) out.push({ type: 'text', value: part });
            if (idx < parts.length - 1) out.push({ type: 'break' });
          });
        } else {
          walk(child, nextInPhrasing);
          out.push(child);
        }
      }
      node.children = out;
    };
    walk(tree, false);
  };
}

const REMARK_PLUGINS_DEFAULT = [remarkGfm, [remarkMath, { singleDollarTextMath: false }]] as NonNullable<
  Parameters<typeof ReactMarkdown>[0]['remarkPlugins']
>;
const REMARK_PLUGINS_HARD_BREAKS = [
  remarkGfm,
  [remarkMath, { singleDollarTextMath: false }],
  remarkHardBreaks,
] as NonNullable<Parameters<typeof ReactMarkdown>[0]['remarkPlugins']>;
const REHYPE_PLUGINS = [rehypeKatex] as NonNullable<
  Parameters<typeof ReactMarkdown>[0]['rehypePlugins']
>;

/** Lines a code block shows before "Show all" (checklist E2). */
const CODE_COLLAPSE_LINES = 30;

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);
  const [wrap, setWrap] = useState(false);
  const lineCount = code.split('\n').length;
  const [expanded, setExpanded] = useState(lineCount <= CODE_COLLAPSE_LINES);

  const highlighted = useMemo(() => {
    const cleanLang = lang.toLowerCase();
    if (cleanLang && hljs.getLanguage(cleanLang)) {
      return hljs.highlight(code, { language: cleanLang }).value;
    }
    return null;
  }, [lang, code]);

  const handleCopy = () => {
    navigator.clipboard?.writeText(code).catch(() => {});
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };

  return (
    <div className="my-2.5 rounded-lg bg-obsidian-surface border border-obsidian-border overflow-hidden">
      <div className="px-3 py-1.5 border-b border-obsidian-border flex items-center justify-between bg-obsidian-elevated/40">
        <span className="font-mono text-[11px] text-obsidian-muted">
          {lang || 'text'} · {lineCount} line{lineCount === 1 ? '' : 's'}
        </span>
        <span className="flex items-center gap-3">
        <button
          type="button"
          onClick={() => setWrap((w) => !w)}
          className={`font-mono text-[11px] transition ${wrap ? 'text-orchid-blue' : 'text-obsidian-muted hover:text-obsidian-text'}`}
        >
          Wrap
        </button>
        <button
          type="button"
          onClick={handleCopy}
          className="font-mono text-[11px] text-obsidian-muted hover:text-obsidian-text flex items-center gap-1 transition"
        >
          {copied ? <Check className="w-3 h-3 text-orchid-emerald" /> : <Copy className="w-3 h-3" />}
          <span>{copied ? 'Copied' : 'Copy'}</span>
        </button>
        </span>
      </div>
      <pre
        className={`p-3 font-mono text-xs leading-relaxed text-obsidian-text ${wrap ? 'whitespace-pre-wrap break-words' : 'overflow-x-auto'} ${
          expanded ? '' : 'max-h-[28rem] overflow-y-hidden'
        }`}
      >
        {highlighted ? (
          <code className="hljs" dangerouslySetInnerHTML={{ __html: highlighted }} />
        ) : (
          <code>{code}</code>
        )}
      </pre>
      {!expanded && (
        <button
          type="button"
          onClick={() => setExpanded(true)}
          className="w-full py-1.5 border-t border-obsidian-border font-mono text-[11px] text-orchid-blue hover:bg-obsidian-elevated/40"
        >
          Show all {lineCount} lines
        </button>
      )}
    </div>
  );
}

export const MarkdownView = memo(function MarkdownView({
  text,
  hardBreaks = false,
}: {
  text: string;
  hardBreaks?: boolean;
}) {
  const normalized = useMemo(() => normalizeLatexDelimiters(text), [text]);

  return (
    <div className="min-w-0 text-[13.5px] leading-relaxed text-obsidian-text space-y-2.5 break-words">
      <ReactMarkdown
        remarkPlugins={hardBreaks ? REMARK_PLUGINS_HARD_BREAKS : REMARK_PLUGINS_DEFAULT}
        rehypePlugins={REHYPE_PLUGINS}
        components={{
          img: ({ alt }) => <span>{alt || "Image"}</span>,
          p: ({ children }) => <p className="leading-relaxed">{children}</p>,
          h1: ({ children }) => (
            <h1 className="text-base font-semibold text-obsidian-text border-b border-obsidian-border pb-1 mt-3">
              {children}
            </h1>
          ),
          h2: ({ children }) => (
            <h2 className="text-[14.5px] font-semibold text-obsidian-text mt-3">{children}</h2>
          ),
          h3: ({ children }) => (
            <h3 className="text-[13.5px] font-semibold text-obsidian-text mt-2">{children}</h3>
          ),
          ul: ({ children }) => <ul className="list-disc pl-5 space-y-1">{children}</ul>,
          ol: ({ children }) => <ol className="list-decimal pl-5 space-y-1">{children}</ol>,
          li: ({ children }) => <li className="text-obsidian-text/95">{children}</li>,
          blockquote: ({ children }) => (
            <blockquote className="pl-3 border-l-2 border-orchid-blue/60 text-obsidian-muted italic">
              {children}
            </blockquote>
          ),
          a: ({ href, children }) => (
            <a
              href={href}
              target="_blank"
              rel="noreferrer"
              title={href}
              onClick={(e) => {
                // Links open in the default browser, never in the app window (E8).
                if (href && /^https?:\/\//i.test(href)) {
                  e.preventDefault();
                  void api.openUrl(href);
                }
              }}
              className="text-orchid-blue hover:underline"
            >
              {children}
            </a>
          ),
          table: ({ children }) => (
            <div className="overflow-x-auto rounded-lg border border-obsidian-border my-2">
              <table className="w-full text-xs text-left border-collapse">{children}</table>
            </div>
          ),
          thead: ({ children }) => (
            <thead className="bg-obsidian-surface text-obsidian-muted font-mono text-[11px]">
              {children}
            </thead>
          ),
          th: ({ children }) => (
            <th className="px-3 py-1.5 border-b border-obsidian-border font-medium">{children}</th>
          ),
          td: ({ children }) => (
            <td className="px-3 py-1.5 border-b border-obsidian-border/60">{children}</td>
          ),
          code: ({ className, children }) => {
            const match = /language-([\w-]+)/.exec(className || '');
            const raw = String(children).replace(/\n$/, '');
            if (match || raw.includes('\n')) {
              return <CodeBlock lang={match ? match[1] : ''} code={raw} />;
            }
            return (
              <code className="font-mono text-xs px-1.5 py-0.5 rounded bg-obsidian-surface border border-obsidian-border text-obsidian-text">
                {children}
              </code>
            );
          },
          pre: ({ children }) => <>{children}</>,
        }}
      >
        {normalized}
      </ReactMarkdown>
    </div>
  );
});
