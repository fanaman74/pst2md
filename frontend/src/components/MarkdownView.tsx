import { Children, cloneElement, isValidElement, useMemo, type ComponentPropsWithoutRef, type ReactNode } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";

function safeUrl(url: string): string {
  const value = url.trim();
  if (/^(https?:|mailto:|tel:)/i.test(value)) return value;
  if (value.startsWith("#") || value.startsWith("/")) return value;
  return "";
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function buildHighlightRegex(terms: string[] | undefined): RegExp | null {
  if (!terms || terms.length === 0) return null;
  const unique = Array.from(
    new Set(
      terms
        .map((t) => t.trim())
        .filter((t) => t.length >= 2)
        .slice(0, 12),
    ),
  ).sort((a, b) => b.length - a.length);
  if (unique.length === 0) return null;
  return new RegExp(`(${unique.map(escapeRegExp).join("|")})`, "gi");
}

function highlightNode(node: ReactNode, regex: RegExp): ReactNode {
  if (typeof node === "string") {
    const parts = node.split(regex);
    if (parts.length <= 1) return node;
    return parts.map((part, idx) =>
      idx % 2 === 1 ? <mark key={idx}>{part}</mark> : part,
    );
  }
  if (Array.isArray(node)) {
    return Children.map(node, (child) => highlightNode(child, regex));
  }
  if (isValidElement<{ children?: ReactNode }>(node) && node.type !== "code" && node.type !== "pre") {
    if (node.props.children === undefined) return node;
    return cloneElement(node, undefined, highlightNode(node.props.children, regex));
  }
  return node;
}

function MarkdownLink({ href, children, ...props }: ComponentPropsWithoutRef<"a">) {
  const url = href ? safeUrl(href) : "";
  if (!url) {
    return <span>{children}</span>;
  }
  const external = /^https?:/i.test(url);
  return (
    <a
      {...props}
      href={url}
      target={external ? "_blank" : undefined}
      rel={external ? "noreferrer noopener" : undefined}
    >
      {children}
    </a>
  );
}

interface MarkdownViewProps {
  markdown: string;
  className?: string;
  highlightTerms?: string[];
}

export function MarkdownView({ markdown, className, highlightTerms }: MarkdownViewProps) {
  const regex = useMemo(() => buildHighlightRegex(highlightTerms), [highlightTerms]);

  const components = useMemo(() => {
    const wrap = <T extends keyof React.JSX.IntrinsicElements>(Tag: T) => {
      return ({ children, ...props }: ComponentPropsWithoutRef<T>) => {
        const Element = Tag as unknown as React.ElementType;
        return <Element {...props}>{regex ? highlightNode(children, regex) : children}</Element>;
      };
    };
    return {
      a: ({ children, ...props }: ComponentPropsWithoutRef<"a">) => (
        <MarkdownLink {...props}>{regex ? highlightNode(children, regex) : children}</MarkdownLink>
      ),
      img: () => null,
      p: wrap("p"),
      li: wrap("li"),
      td: wrap("td"),
      th: wrap("th"),
      blockquote: wrap("blockquote"),
      h1: wrap("h1"),
      h2: wrap("h2"),
      h3: wrap("h3"),
      h4: wrap("h4"),
    };
  }, [regex]);

  return (
    <div className={`email-prose ${className ?? ""}`}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        skipHtml
        urlTransform={safeUrl}
        components={components}
      >
        {markdown}
      </ReactMarkdown>
    </div>
  );
}
