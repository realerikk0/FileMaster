import { useEffect, useId, useRef } from "react";
import type { ReactNode } from "react";
import { createPortal } from "react-dom";
import { X } from "lucide-react";

export function IconButton({
  title,
  children,
  onClick,
  disabled,
}: {
  title: string;
  children: ReactNode;
  onClick: () => void;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      className="icon-button"
      title={title}
      aria-label={title}
      onClick={onClick}
      disabled={disabled}
    >
      {children}
    </button>
  );
}
const modalStack: symbol[] = [];

// Native window events bypass the DOM backdrop, so check the shared modal gate.
export function mainViewIsVisible(): boolean {
  const root = document.getElementById("root");
  return (
    document.visibilityState === "visible" &&
    document.documentElement.dataset.contextMenuOpen !== "true" &&
    !!root &&
    root.getAttribute("aria-hidden") !== "true"
  );
}

export function Modal({
  title,
  children,
  onClose,
  className = "",
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  className?: string;
}) {
  const ref = useRef<HTMLElement>(null);
  const titleId = useId();
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const focusable =
    'button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])';
  useEffect(() => {
    const token = Symbol("modal");
    modalStack.push(token);
    const previousFocus = document.activeElement as HTMLElement | null;
    const previousOverflow = document.body.style.overflow;
    const appRoot = document.getElementById("root");
    const previousHidden = appRoot?.getAttribute("aria-hidden");
    document.body.style.overflow = "hidden";
    const focusFirst = () =>
      (
        ref.current?.querySelector<HTMLElement>(focusable) ?? ref.current
      )?.focus();
    focusFirst();
    appRoot?.setAttribute("aria-hidden", "true");
    const guardFocus = (event: FocusEvent) => {
      if (modalStack[modalStack.length - 1] !== token) return;
      if (
        event.target instanceof Element &&
        event.target.closest("[data-filemaster-context-menu]")
      )
        return;
      if (ref.current && !ref.current.contains(event.target as Node))
        focusFirst();
    };
    const guardKeys = (event: KeyboardEvent) => {
      if (modalStack[modalStack.length - 1] !== token) return;
      if (document.documentElement.dataset.contextMenuOpen === "true") return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        closeRef.current();
      }
      if (event.key !== "Tab") return;
      const elements = Array.from(
        ref.current?.querySelectorAll<HTMLElement>(focusable) ?? [],
      ).filter((element) => element.getClientRects().length > 0);
      const first = elements[0];
      const last = elements[elements.length - 1];
      if (!ref.current?.contains(document.activeElement)) {
        event.preventDefault();
        (first ?? ref.current)?.focus();
      } else if (!first) {
        event.preventDefault();
        ref.current?.focus();
      } else if (
        event.shiftKey &&
        (document.activeElement === first ||
          document.activeElement === ref.current)
      ) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("focusin", guardFocus);
    document.addEventListener("keydown", guardKeys);
    return () => {
      const index = modalStack.indexOf(token);
      if (index >= 0) modalStack.splice(index, 1);
      document.removeEventListener("focusin", guardFocus);
      document.removeEventListener("keydown", guardKeys);
      document.body.style.overflow = previousOverflow;
      if (previousHidden === null || previousHidden === undefined)
        appRoot?.removeAttribute("aria-hidden");
      else appRoot?.setAttribute("aria-hidden", previousHidden);
      previousFocus?.focus();
    };
  }, []);
  return createPortal(
    <div
      className="modal-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <section
        className={`modal ${className}`}
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
      >
        <div className="modal-header">
          <h2 id={titleId}>{title}</h2>
          <IconButton title="关闭对话框" onClick={onClose}>
            <X size={19} />
          </IconButton>
        </div>
        {children}
      </section>
    </div>,
    document.body,
  );
}
