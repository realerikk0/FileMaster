import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import { createPortal } from "react-dom";
import "./context-menu.css";

export type ContextMenuItem = {
  id: string;
  label: string;
  onSelect: () => void | Promise<void>;
  disabled?: boolean;
  danger?: boolean;
  separatorBefore?: boolean;
  shortcut?: string;
};
type MenuOptions = { label: string; items: ContextMenuItem[] };
type MenuState = MenuOptions & {
  x: number;
  y: number;
  trigger: HTMLElement | null;
  restore: () => void;
};
type MenuApi = {
  openContextMenu: (
    event: ReactMouseEvent | MouseEvent,
    options: MenuOptions,
  ) => void;
  closeContextMenu: () => void;
};
const MenuContext = createContext<MenuApi | null>(null);

export function useContextMenu(): MenuApi {
  const context = useContext(MenuContext);
  if (!context) throw new Error("右键菜单需要 ContextMenuProvider");
  return context;
}

type TextControl = HTMLInputElement | HTMLTextAreaElement;
const edits = new WeakMap<TextControl, number>();
const textInputTypes = new Set([
  "text",
  "search",
  "url",
  "tel",
  "email",
  "password",
  "number",
]);
function textControl(target: Element | null): TextControl | null {
  if (target instanceof HTMLTextAreaElement) return target;
  if (target instanceof HTMLInputElement && textInputTypes.has(target.type))
    return target;
  return null;
}
function restoreSelection(
  element: TextControl,
  start: number | null,
  end: number | null,
) {
  if (!element.isConnected) return;
  element.focus({ preventScroll: true });
  if (start !== null && end !== null) {
    try {
      element.setSelectionRange(start, end);
    } catch {
      /* Non-selection input types. */
    }
  }
}
async function copyText(value: string) {
  if (!navigator.clipboard?.writeText)
    throw new Error("当前环境无法访问剪贴板，请使用系统复制快捷键");
  await navigator.clipboard.writeText(value);
}

function editableOptions(
  element: TextControl,
): MenuOptions & { restore: () => void } {
  const value = element.value;
  const start = element.selectionStart;
  const end = element.selectionEnd;
  const version = edits.get(element) ?? 0;
  const password =
    element instanceof HTMLInputElement && element.type === "password";
  const hasSelectionRange = start !== null && end !== null;
  const selected = hasSelectionRange ? value.slice(start, end) : value;
  const canEdit = !element.disabled && !element.readOnly;
  const restore = () => restoreSelection(element, start, end);
  // Clipboard reads may finish after another conversation/modal has taken focus.
  // Never apply a pending edit unless this exact control and selection are intact.
  const unchanged = () =>
    element.isConnected &&
    document.activeElement === element &&
    element.value === value &&
    (edits.get(element) ?? 0) === version &&
    !element.disabled &&
    !element.readOnly &&
    element.selectionStart === start &&
    element.selectionEnd === end;
  const replace = (inserted: string, inputType: string) => {
    if (!unchanged()) throw new Error("输入内容或焦点已改变，请重新执行操作");
    const from = start ?? 0;
    const to = end ?? value.length;
    const capacity =
      element.maxLength < 0
        ? Infinity
        : Math.max(0, element.maxLength - (value.length - (to - from)));
    const text = inserted.slice(0, capacity);
    const next = value.slice(0, from) + text + value.slice(to);
    if (
      element instanceof HTMLInputElement &&
      element.type === "number" &&
      next
    ) {
      const probe = document.createElement("input");
      probe.type = "number";
      probe.value = next;
      if (!probe.value) throw new Error("剪贴板内容不是有效数字，原内容已保留");
    }
    if (inputType === "insertFromPaste" && !text) return;
    if (!hasSelectionRange) element.select();
    // Native editing emits the input event React observes and keeps this change
    // in the browser's undo history. A value setter + synthetic input event
    // updates React but silently makes menu edits impossible to undo.
    const applied = document.execCommand(
      inputType === "deleteByCut" ? "delete" : "insertText",
      false,
      text,
    );
    if (!applied || (next !== value && element.value === value)) {
      throw new Error("当前环境无法执行可撤销编辑，请使用系统剪切或粘贴快捷键");
    }
  };
  const modifier = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl+";
  return {
    label: "文本编辑",
    restore,
    items: [
      {
        id: "cut",
        label: hasSelectionRange ? "剪切" : "剪切全部",
        shortcut: `${modifier}X`,
        disabled: !canEdit || password || !selected,
        onSelect: async () => {
          await copyText(selected);
          replace("", "deleteByCut");
        },
      },
      {
        id: "copy",
        label: hasSelectionRange ? "复制" : "复制内容",
        shortcut: `${modifier}C`,
        disabled: element.disabled || password || !selected,
        onSelect: () => copyText(selected),
      },
      {
        id: "paste",
        label: hasSelectionRange ? "粘贴" : "粘贴并替换",
        shortcut: `${modifier}V`,
        disabled: !canEdit,
        onSelect: async () => {
          if (!navigator.clipboard?.readText)
            throw new Error("当前环境无法读取剪贴板，请使用系统粘贴快捷键");
          const text = await navigator.clipboard.readText();
          if (text) replace(text, "insertFromPaste");
        },
      },
      {
        id: "select-all",
        label: "全选",
        shortcut: `${modifier}A`,
        separatorBefore: true,
        disabled: element.disabled || !value || !hasSelectionRange,
        onSelect: () => {
          if (element.isConnected) {
            element.focus({ preventScroll: true });
            element.select();
          }
        },
      },
    ],
  };
}

export function ContextMenuProvider({ children }: { children: ReactNode }) {
  const [menu, setMenu] = useState<MenuState | null>(null);
  const current = useRef<MenuState | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const [position, setPosition] = useState({ left: 0, top: 0 });
  const close = useCallback((restore = true) => {
    const previous = current.current;
    if (!previous) return;
    current.current = null;
    delete document.documentElement.dataset.contextMenuOpen;
    setMenu(null);
    if (restore) previous.restore();
    // The chat read-watermark effect already listens to this visibility signal.
    window.dispatchEvent(new Event("focus"));
  }, []);
  const closeContextMenu = useCallback(() => close(), [close]);
  const openContextMenu = useCallback(
    (event: ReactMouseEvent | MouseEvent, options: MenuOptions) => {
      event.preventDefault();
      event.stopPropagation();
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest("[data-filemaster-context-menu]")) return;
      const candidate =
        event.currentTarget instanceof HTMLElement
          ? event.currentTarget
          : target;
      const trigger =
        candidate instanceof HTMLElement
          ? candidate
          : (candidate?.parentElement ?? null);
      const previousFocus =
        document.activeElement instanceof HTMLElement
          ? document.activeElement
          : null;
      const editor = textControl(target);
      const restore = editor
        ? (() => {
            const start = editor.selectionStart;
            const end = editor.selectionEnd;
            return () => restoreSelection(editor, start, end);
          })()
        : () => {
            if (trigger?.isConnected) trigger.focus({ preventScroll: true });
            if (
              document.activeElement !== trigger &&
              previousFocus?.isConnected
            )
              previousFocus.focus({ preventScroll: true });
          };
      const next = {
        ...options,
        x: event.clientX,
        y: event.clientY,
        trigger,
        restore,
      };
      current.current = next;
      document.documentElement.dataset.contextMenuOpen = "true";
      setError(null);
      setPosition({ left: event.clientX, top: event.clientY });
      setMenu(next);
    },
    [],
  );
  const select = useCallback(
    (item: ContextMenuItem) => {
      if (item.disabled) return;
      close();
      try {
        void Promise.resolve(item.onSelect()).catch((failure: unknown) =>
          setError(
            failure instanceof Error ? failure.message : String(failure),
          ),
        );
      } catch (failure) {
        setError(failure instanceof Error ? failure.message : String(failure));
      }
    },
    [close],
  );

  useEffect(() => {
    const blockNative = (event: MouseEvent) => event.preventDefault();
    const fallback = (event: MouseEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (
        !target ||
        target.closest(
          "canvas, .screenshot-root, [data-context-menu='none'], [data-filemaster-context-menu]",
        )
      )
        return;
      const editor = textControl(target);
      if (editor) {
        const options = editableOptions(editor);
        openContextMenu(event, options);
        if (current.current) current.current.restore = options.restore;
        return;
      }
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed || !selection.rangeCount) {
        close(false);
        return;
      }
      const ancestor = selection.getRangeAt(0).commonAncestorContainer;
      if (!target.contains(ancestor) && !ancestor.contains(target)) {
        close(false);
        return;
      }
      const text = selection.toString();
      const range = selection.getRangeAt(0).cloneRange();
      openContextMenu(event, {
        label: "选中文字",
        items: [
          {
            id: "copy-selection",
            label: "复制",
            onSelect: () => copyText(text),
          },
        ],
      });
      if (current.current) {
        const restoreFocus = current.current.restore;
        current.current.restore = () => {
          restoreFocus();
          if (!range.commonAncestorContainer.isConnected) return;
          const selected = window.getSelection();
          selected?.removeAllRanges();
          selected?.addRange(range);
        };
      }
    };
    const input = (event: Event) => {
      const editor = textControl(
        event.target instanceof Element ? event.target : null,
      );
      if (editor) edits.set(editor, (edits.get(editor) ?? 0) + 1);
    };
    const pointer = (event: PointerEvent) => {
      if (current.current && !menuRef.current?.contains(event.target as Node))
        close(false);
    };
    const key = (event: KeyboardEvent) => {
      const node = event.target instanceof Element ? event.target : null;
      const open = current.current;
      if (!open) {
        if (
          !(
            event.key === "ContextMenu" ||
            (event.key === "F10" && event.shiftKey)
          )
        )
          return;
        if (
          node?.closest("canvas, .screenshot-root, [data-context-menu='none']")
        )
          return;
        if (!(node instanceof HTMLElement)) return;
        event.preventDefault();
        event.stopPropagation();
        const rect = node.getBoundingClientRect();
        node.dispatchEvent(
          new MouseEvent("contextmenu", {
            bubbles: true,
            cancelable: true,
            button: 2,
            clientX: rect.left + Math.min(24, rect.width / 2),
            clientY: rect.top + Math.min(24, rect.height / 2),
          }),
        );
        return;
      }
      if (event.key === "Escape" || event.key === "Tab") {
        if (event.key === "Escape") event.preventDefault();
        event.stopPropagation();
        close();
        return;
      }
      const buttons = Array.from(
        menuRef.current?.querySelectorAll<HTMLButtonElement>(
          "button:not(:disabled)",
        ) ?? [],
      );
      if (!buttons.length) return;
      const index = buttons.indexOf(
        document.activeElement as HTMLButtonElement,
      );
      let next: number | null = null;
      if (event.key === "ArrowDown") next = (index + 1) % buttons.length;
      if (event.key === "ArrowUp")
        next = (index - 1 + buttons.length) % buttons.length;
      if (event.key === "Home") next = 0;
      if (event.key === "End") next = buttons.length - 1;
      if (next !== null) {
        event.preventDefault();
        event.stopPropagation();
        buttons[next].focus();
        return;
      }
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        event.stopPropagation();
        buttons[index]?.click();
      }
    };
    const scroll = (event: Event) => {
      if (!menuRef.current?.contains(event.target as Node)) close(false);
    };
    const blur = () => close(false);
    const focus = (event: FocusEvent) => {
      if (current.current && !menuRef.current?.contains(event.target as Node))
        close(false);
    };
    const observer = new MutationObserver(() => {
      if (current.current?.trigger && !current.current.trigger.isConnected)
        close(false);
    });
    observer.observe(document.body, { childList: true, subtree: true });
    document.addEventListener("contextmenu", blockNative, true);
    document.addEventListener("contextmenu", fallback);
    document.addEventListener("input", input, true);
    document.addEventListener("pointerdown", pointer, true);
    document.addEventListener("keydown", key, true);
    document.addEventListener("scroll", scroll, true);
    document.addEventListener("focusin", focus);
    window.addEventListener("resize", blur);
    window.addEventListener("blur", blur);
    return () => {
      observer.disconnect();
      document.removeEventListener("contextmenu", blockNative, true);
      document.removeEventListener("contextmenu", fallback);
      document.removeEventListener("input", input, true);
      document.removeEventListener("pointerdown", pointer, true);
      document.removeEventListener("keydown", key, true);
      document.removeEventListener("scroll", scroll, true);
      document.removeEventListener("focusin", focus);
      window.removeEventListener("resize", blur);
      window.removeEventListener("blur", blur);
      current.current = null;
      delete document.documentElement.dataset.contextMenuOpen;
    };
  }, [close, openContextMenu]);

  useLayoutEffect(() => {
    if (!menu || !menuRef.current) return;
    const bounds = menuRef.current.getBoundingClientRect();
    const gap = 8;
    setPosition({
      left: Math.max(
        gap,
        Math.min(menu.x, window.innerWidth - bounds.width - gap),
      ),
      top: Math.max(
        gap,
        Math.min(menu.y, window.innerHeight - bounds.height - gap),
      ),
    });
    (
      menuRef.current.querySelector<HTMLButtonElement>(
        "button:not(:disabled)",
      ) ?? menuRef.current
    ).focus({ preventScroll: true });
  }, [menu]);
  useEffect(() => {
    if (!error) return;
    const timer = window.setTimeout(() => setError(null), 6000);
    return () => window.clearTimeout(timer);
  }, [error]);

  return (
    <MenuContext.Provider value={{ openContextMenu, closeContextMenu }}>
      {children}
      {menu &&
        createPortal(
          <div
            ref={menuRef}
            className="context-menu"
            data-filemaster-context-menu="true"
            role="menu"
            aria-label={menu.label}
            tabIndex={-1}
            style={position}
            onContextMenu={(event) => {
              event.preventDefault();
              event.stopPropagation();
            }}
          >
            {menu.items.map((item) => (
              <div key={item.id} role="none">
                {item.separatorBefore && (
                  <div className="context-menu-separator" role="separator" />
                )}
                <button
                  type="button"
                  role="menuitem"
                  tabIndex={-1}
                  disabled={item.disabled}
                  className={
                    item.danger
                      ? "context-menu-item danger"
                      : "context-menu-item"
                  }
                  onClick={() => select(item)}
                >
                  <span>{item.label}</span>
                  {item.shortcut && <kbd>{item.shortcut}</kbd>}
                </button>
              </div>
            ))}
          </div>,
          document.body,
        )}
      {error &&
        createPortal(
          <div className="context-menu-error" role="alert">
            {error}
          </div>,
          document.body,
        )}
    </MenuContext.Provider>
  );
}
