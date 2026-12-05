import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Check, ChevronDown, Search, X } from "lucide-react";
import { cx, formatNumber } from "../lib/format";

export interface SearchOption {
  value: string;
  label: string;
  meta?: string;
  count?: number;
}

interface SearchableSelectProps {
  value: string;
  options: SearchOption[];
  onChange: (value: string) => void;
  ariaLabel: string;
  placeholder: string;
  searchPlaceholder: string;
  allLabel?: string;
  emptyLabel?: string;
  maxVisible?: number;
}

export function SearchableSelect({
  value,
  options,
  onChange,
  ariaLabel,
  placeholder,
  searchPlaceholder,
  allLabel,
  emptyLabel = "No matches",
  maxVisible = 80,
}: SearchableSelectProps) {
  const rootRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const selected = options.find((option) => option.value === value) ?? null;

  const filtered = useMemo(() => {
    const needle = query.trim().toLocaleLowerCase();
    const matches = needle
      ? options.filter((option) =>
          [option.label, option.meta ?? "", option.value]
            .join(" ")
            .toLocaleLowerCase()
            .includes(needle),
        )
      : options;
    return matches.slice(0, maxVisible);
  }, [maxVisible, options, query]);

  const visible = useMemo(() => {
    if (!allLabel || query.trim()) return filtered;
    return [{ value: "", label: allLabel }, ...filtered];
  }, [allLabel, filtered, query]);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setActive(0);
    const focusTimer = window.setTimeout(() => inputRef.current?.focus(), 20);
    const onPointerDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => {
      window.clearTimeout(focusTimer);
      document.removeEventListener("mousedown", onPointerDown);
    };
  }, [open]);

  useEffect(() => {
    if (active >= visible.length) setActive(Math.max(0, visible.length - 1));
  }, [active, visible.length]);

  function choose(option: SearchOption | undefined) {
    if (!option) return;
    onChange(option.value);
    setOpen(false);
    window.setTimeout(() => triggerRef.current?.focus(), 20);
  }

  function onInputKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActive((current) => Math.min(Math.max(0, visible.length - 1), current + 1));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setActive((current) => Math.max(0, current - 1));
    } else if (event.key === "Enter") {
      event.preventDefault();
      choose(visible[active]);
    } else if (event.key === "Escape") {
      event.preventDefault();
      setOpen(false);
      window.setTimeout(() => triggerRef.current?.focus(), 20);
    }
  }

  return (
    <div className="combo" ref={rootRef}>
      <div className={cx("combo-control", open && "is-open")}>
        <button
          ref={triggerRef}
          type="button"
          className="combo-trigger"
          aria-haspopup="listbox"
          aria-expanded={open}
          aria-label={ariaLabel}
          onClick={() => setOpen((current) => !current)}
          onKeyDown={(event) => {
            if (event.key === "ArrowDown" || event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              setOpen(true);
            }
          }}
        >
          <span className={selected ? "combo-value" : "combo-placeholder"} title={selected?.label}>
            {selected?.label ?? placeholder}
          </span>
        </button>
        {value ? (
          <button
            type="button"
            className="combo-clear"
            aria-label={`Clear ${ariaLabel.toLowerCase()}`}
            title="Clear selection"
            onClick={(event) => {
              event.stopPropagation();
              onChange("");
            }}
          >
            <X size={11} />
          </button>
        ) : null}
        <ChevronDown size={12} strokeWidth={2} className="combo-chevron" aria-hidden="true" />
      </div>

      {open ? (
        <div className="combo-pop" role="dialog" aria-label={ariaLabel}>
          <div className="combo-search">
            <Search size={12} strokeWidth={2} aria-hidden="true" />
            <input
              ref={inputRef}
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setActive(0);
              }}
              onKeyDown={onInputKeyDown}
              placeholder={searchPlaceholder}
              aria-label={searchPlaceholder}
              autoComplete="off"
              spellCheck={false}
            />
            {query ? (
              <button type="button" className="combo-search-clear" onClick={() => setQuery("")} aria-label="Clear search">
                <X size={10} />
              </button>
            ) : null}
          </div>

          <div className="combo-list" role="listbox" aria-label={ariaLabel}>
            {visible.length === 0 ? <p className="combo-empty">{emptyLabel}</p> : null}
            {visible.map((option, index) => {
              const isSelected = option.value === value;
              return (
                <button
                  key={option.value || "__all__"}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  className={cx(
                    "combo-option",
                    index === active && "is-active",
                    isSelected && "is-selected",
                  )}
                  onMouseEnter={() => setActive(index)}
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => choose(option)}
                >
                  <span className="combo-option-copy">
                    <span className="combo-option-label">{option.label}</span>
                    {option.meta ? <span className="combo-option-meta">{option.meta}</span> : null}
                  </span>
                  {option.count !== undefined ? <span className="combo-count">{formatNumber(option.count)}</span> : null}
                  {isSelected ? <Check size={12} strokeWidth={2.2} className="combo-check" /> : null}
                </button>
              );
            })}
          </div>
          <div className="combo-foot">
            {query.trim()
              ? `${filtered.length === maxVisible ? "First " : ""}${formatNumber(filtered.length)} match${filtered.length === 1 ? "" : "es"}`
              : "Type to search"}
          </div>
        </div>
      ) : null}
    </div>
  );
}
