import { useCallback, useEffect, useRef, useState } from "react";
import type { PointerEvent as ReactPointerEvent } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { command, errorMessage } from "./bridge";
import "./screenshot.css";

type Surface = { path: string; width: number; height: number };
type Point = { x: number; y: number };
type Rectangle = Point & { width: number; height: number };

export function ScreenshotOverlay() {
  const [surface, setSurface] = useState<Surface | null>(null);
  const [rectangle, setRectangle] = useState<Rectangle | null>(null);
  const [error, setError] = useState<string | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const start = useRef<Point | null>(null);
  const busy = useRef(false);
  const finish = useCallback(async (rect: Rectangle | null) => {
    if (busy.current) return;
    busy.current = true;
    try { await command("finish_screenshot", { rect }); }
    catch (failure) { setError(errorMessage(failure)); busy.current = false; }
  }, []);

  useEffect(() => {
    let disposed = false;
    void command<Surface>("get_screenshot_surface").then((value) => {
      if (!disposed) setSurface(value);
    }).catch((failure) => { if (!disposed) setError(errorMessage(failure)); });
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.preventDefault(); void finish(null); }
    };
    document.addEventListener("keydown", key);
    return () => { disposed = true; document.removeEventListener("keydown", key); };
  }, [finish]);

  const physicalPoint = (event: ReactPointerEvent): Point | null => {
    const bounds = root.current?.getBoundingClientRect();
    if (!surface || !bounds || !bounds.width || !bounds.height) return null;
    return {
      x: Math.max(0, Math.min(surface.width, (event.clientX - bounds.left) * surface.width / bounds.width)),
      y: Math.max(0, Math.min(surface.height, (event.clientY - bounds.top) * surface.height / bounds.height)),
    };
  };
  const selection = (end: Point): Rectangle | null => {
    if (!start.current) return null;
    return {
      x: Math.min(start.current.x, end.x), y: Math.min(start.current.y, end.y),
      width: Math.abs(end.x - start.current.x), height: Math.abs(end.y - start.current.y),
    };
  };

  return (
    <div ref={root} className="screenshot-root" role="application" aria-label="框选截图，按 Escape 取消"
      onContextMenu={(event) => { event.preventDefault(); void finish(null); }}
      onPointerDown={(event) => {
        if (event.button !== 0 || busy.current || !surface) return;
        start.current = physicalPoint(event);
        setRectangle(null);
        event.currentTarget.setPointerCapture(event.pointerId);
      }}
      onPointerMove={(event) => {
        const point = physicalPoint(event);
        if (point && start.current) setRectangle(selection(point));
      }}
      onPointerUp={(event) => {
        const point = physicalPoint(event);
        const rect = point && selection(point);
        start.current = null;
        if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
        if (rect && rect.width >= 2 && rect.height >= 2) void finish(rect);
      }}
    >
      {surface && <img className="screenshot-desktop" src={convertFileSrc(surface.path)} alt="" draggable={false} />}
      <div className="screenshot-shade" />
      {rectangle && surface && <div className="screenshot-selection" style={{
        left: `${rectangle.x / surface.width * 100}%`, top: `${rectangle.y / surface.height * 100}%`,
        width: `${rectangle.width / surface.width * 100}%`, height: `${rectangle.height / surface.height * 100}%`,
      }}><span>{Math.round(rectangle.width)} × {Math.round(rectangle.height)}</span></div>}
      <div className="screenshot-instructions" onPointerDown={(event) => event.stopPropagation()}>
        <span>{error ?? (surface ? "拖动框选区域 · 松开后预览 · Esc 或右键取消" : "正在准备截图…")}</span>
        <button type="button" onClick={() => void finish(null)}>取消</button>
      </div>
    </div>
  );
}
