import { useCallback, useEffect, useRef, useState } from "react";
import type {
  KeyboardEvent as ReactKeyboardEvent,
  PointerEvent as ReactPointerEvent,
} from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Clipboard, Maximize2, Monitor, Unplug, X } from "lucide-react";
import { command, desktop, errorMessage } from "./bridge";
import {
  frameSizeUpdater,
  imagePoint,
  MAX_CLIPBOARD_BYTES,
  parseRemoteFrame,
  remoteButton,
  RemoteInputQueue,
  remoteSessions,
  supportedKey,
} from "./remote";
import { useRemoteStatus } from "./useRemoteStatus";
import { RemoteParticipants } from "./RemoteParticipants";
import type { RemoteInput } from "./types";
import { newerOperation, operationLabel, type RemoteOperation, type RemoteObservation, type RemoteWindow } from "./remoteOperations";

export function RemoteViewer({ id }: { id: string }) {
  const { status, error: statusError, refresh } = useRemoteStatus();
  const session =
    remoteSessions(status).find((candidate) => candidate.id === id) ?? null;
  const active =
    session?.role === "controller" &&
    session.state === "active" &&
    !statusError;
  const ended = !!status && !session;
  const [observation, setObservation] = useState<RemoteOperation | null>(null);
  const [currentOperation, setCurrentOperation] = useState<RemoteOperation | null>(null);
  const [operationHistory, setOperationHistory] = useState<RemoteOperation[]>([]);
  const [inputCaptured, setInputCaptured] = useState(false);
  const [clipboardOpen, setClipboardOpen] = useState(false);
  const [text, setText] = useState("");
  const [clipboardMessage, setClipboardMessage] = useState("");
  const [allowMultiline, setAllowMultiline] = useState(false);
  const [busy, setBusy] = useState(false);
  const [clipboardTarget, setClipboardTarget] = useState<{
    id: string;
    generation: string;
    window: RemoteWindow;
  } | null>(null);
  const clipboardObservation = useRef(0);
  const operationSequence = useRef(0);
  const operationScope=useRef({id,generation:""});
  const activeLease=useRef<{id:string;generation:string;leaseId:unknown}|null>(null);
  const operationSupported = (session?.operation_version ?? 0) >= 1;
  const generation = session?.session_generation ?? "";
  operationScope.current={id,generation};
  const observed = observation?.result as RemoteObservation | null;
  const foreground = observed?.foreground?.foregroundWindow;
  const guardedInputAvailable = operationSupported && observed?.foregroundError?.code !== "unsupported";
  const pasteTarget = clipboardTarget?.id === id && clipboardTarget.generation === generation
    ? clipboardTarget.window
    : null;
  const runOperation = useCallback(async (action: string, extra: Record<string, unknown> = {}) => {
    return command<RemoteOperation>("remote_operation", { id, action, args: {sessionId:id, sessionGeneration:generation, ...extra} });
  }, [id, generation]);
  useEffect(() => {
    setObservation(null);
    setCurrentOperation(null);
    setClipboardOpen(false);
    setClipboardTarget(null);
    setText("");
    setClipboardMessage("");
    setAllowMultiline(false);
    setBusy(false);
    clipboardObservation.current++;
    operationSequence.current++;
  }, [id, generation]);
  useEffect(() => {
    if (!desktop || !active || !operationSupported) return;
    let stopped=false;
    let timer: number | undefined;
    const poll=async()=>{
      try {const value=await runOperation("session_state");if(!stopped)setObservation(previous=>value.status==="succeeded"?newerOperation(previous,value,id,generation):null);}
      catch {if(!stopped)setObservation(null);}
      finally {if(!stopped)timer=window.setTimeout(()=>void poll(),1000);}
    };
    void poll();
    return()=>{stopped=true;if(timer!==undefined)window.clearTimeout(timer);};
  }, [active,operationSupported,runOperation,id,generation]);
  const recordOperation = (value: RemoteOperation, sequence: number) => {
    if(sequence!==operationSequence.current||value.sessionId!==operationScope.current.id||value.sessionGeneration!==operationScope.current.generation)return;
    const receipt={...value,result:null};
    setCurrentOperation(previous=>newerOperation(previous,receipt,id,generation));setOperationHistory(history=>[receipt,...history].slice(0,30));
  };
  const withLease = async (action: string, extra: Record<string, unknown>, sequence: number) => {
    const cancelled=()=>sequence!==operationSequence.current||operationScope.current.id!==id||operationScope.current.generation!==generation;
    const acquired=await runOperation("control_acquire",{requestId:crypto.randomUUID(),leaseMs:15000});
    if(acquired.status!=="succeeded")return acquired;
    const controlLeaseId=acquired.result?.controlLeaseId;
    activeLease.current={id,generation,leaseId:controlLeaseId};
    try {
      if(cancelled())throw new Error("已取消后续输入；已执行的阶段请查询操作记录");
      let target=extra;
      if(action==="input_paste") {
        const focused=await runOperation("window_focus",{windowId:extra.expectedWindowId,controlLeaseId,requestId:crypto.randomUUID()});
        if(focused.status!=="succeeded")return focused;
        const restored=focused.result?.foregroundWindow as RemoteWindow | undefined;
        if(!restored||restored.windowId!==extra.expectedWindowId)throw new Error("原目标窗口无法确认，已停止粘贴");
        target={...extra,expectedFocusVersion:restored.focusVersion};
      }
      if(cancelled())throw new Error("已取消后续输入；已执行的阶段请查询操作记录");
      return await runOperation(action,{...target,controlLeaseId,requestId:crypto.randomUUID()});
    }
    finally {
      if(activeLease.current?.leaseId===controlLeaseId)activeLease.current=null;
      try {
        const released=await runOperation("control_release",{controlLeaseId,requestId:crypto.randomUUID()});
        if(!cancelled()&&released.status!=="succeeded") {
          recordOperation(released,sequence);setError("输入操作已有回执，但释放尚未确认；请查询并观察远端键鼠状态。");
        }
      } catch {if(!cancelled())setError("输入操作已有回执，但未收到释放确认；请查询并观察远端键鼠状态。");}
    }
  };
  const [error, setError] = useState<string | null>(null);
  const [frameSize, setFrameSize] = useState<{
    width: number;
    height: number;
  } | null>(null);
  const [fit, setFit] = useState(true);
  const [fullscreen, setFullscreen] = useState(false);
  const [pendingDisplay, setPendingDisplay] = useState<string | null>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const input = useRef<RemoteInputQueue | null>(null);
  const captured = useRef(false);
  const frameRevision = useRef<number | null>(null);
  const pressed = useRef(new Set<string>());
  const capturedPointers = useRef(new Set<number>());
  const wheel = useRef({ x: 0, y: 0 });
  const sessionRef = useRef(!!session);
  sessionRef.current = !!session;
  const canControl = active && !!frameSize && !busy && !pendingDisplay;
  const controlRef = useRef(canControl);
  controlRef.current = canControl;

  const clearCapture = useCallback(() => {
    captured.current = false;
    setInputCaptured(false);
    pressed.current.clear();
    const pointerIds = [...capturedPointers.current];
    capturedPointers.current.clear();
    const target = canvas.current;
    for (const pointerId of pointerIds) {
      if (target?.hasPointerCapture(pointerId)) target.releasePointerCapture(pointerId);
    }
    wheel.current = { x: 0, y: 0 };
  }, []);

  const release = useCallback(() => {
    clearCapture();
    if (sessionRef.current) input.current?.push({ type: "release_all" });
  }, [clearCapture]);

  const sendInput = useCallback((event: RemoteInput) => {
    if (captured.current && controlRef.current && frameRevision.current !== null)
      input.current?.push(event, frameRevision.current);
  }, []);

  useEffect(() => {
    if (!desktop) return;
    const queue = new RemoteInputQueue(
      (event, revision) =>
        command("remote_input", { id, input: event, revision }),
      (failure) => {
        clearCapture();
        setError(errorMessage(failure));
      },
    );
    input.current = queue;
    const blur = () => release();
    const visibility = () => {
      if (document.visibilityState !== "visible") release();
    };
    window.addEventListener("blur", blur);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      window.removeEventListener("blur", blur);
      document.removeEventListener("visibilitychange", visibility);
      queue.stop();
      if (input.current === queue) input.current = null;
      // Native CloseRequested owns disconnect; StrictMode effect cleanup must not end a session.
    };
  }, [id, clearCapture, release]);

  useEffect(() => {
    if (!active) release();
  }, [active, release]);

  useEffect(() => {
    if (!pendingDisplay) return;
    if (session?.display_id === pendingDisplay || ended) {
      setPendingDisplay(null);
      return;
    }
    const timer = window.setTimeout(() => {
      setPendingDisplay(null);
      setError("切换显示器超时，已恢复当前显示器；请重试");
    }, 10_000);
    return () => window.clearTimeout(timer);
  }, [pendingDisplay, session?.display_id, ended]);

  useEffect(() => {
    if (frameRevision.current !== null) release();
    setFrameSize(null);
    frameRevision.current = null;
    if (!desktop || !active || pendingDisplay) return;
    let disposed = false;
    let timer: number | undefined;
    const drawFrame = async () => {
      const started = performance.now();
      try {
        const bytes = await command<ArrayBuffer>("remote_frame", { id });
        if (disposed) return;
        if (bytes.byteLength > 0) {
          const frame = parseRemoteFrame(bytes);
          const bitmap = await createImageBitmap(
            new Blob([frame.jpeg], { type: "image/jpeg" }),
          );
          try {
            if (disposed) return;
            if (bitmap.width !== frame.width || bitmap.height !== frame.height)
              throw new Error("远端画面尺寸无效");
            const target = canvas.current;
            if (target) {
              if (target.width !== bitmap.width) target.width = bitmap.width;
              if (target.height !== bitmap.height)
                target.height = bitmap.height;
              const context = target.getContext("2d", { alpha: false });
              if (!context) throw new Error("无法创建画面显示上下文");
              if (
                frameRevision.current !== null &&
                frameRevision.current !== frame.revision
              )
                release();
              context.drawImage(bitmap, 0, 0);
              frameRevision.current = frame.revision;
              setFrameSize(frameSizeUpdater(bitmap));
            }
          } finally {
            bitmap.close();
          }
        }
      } catch (failure) {
        if (!disposed) {
          setError(errorMessage(failure));
          setFrameSize(null);
          frameRevision.current = null;
          release();
        }
      }
      if (!disposed)
        timer = window.setTimeout(
          () => void drawFrame(),
          Math.max(15, 1000 / 15 - (performance.now() - started)),
        );
    };
    void drawFrame();
    return () => {
      disposed = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [id, active, session?.display_id, release, pendingDisplay]);

  useEffect(() => {
    const target = canvas.current;
    if (!target) return;
    const onWheel = (event: WheelEvent) => {
      if (
        !controlRef.current ||
        !captured.current ||
        !imagePoint(
          event.clientX,
          event.clientY,
          target.getBoundingClientRect(),
          target.width,
          target.height,
        )
      )
        return;
      event.preventDefault();
      const scale =
        event.deltaMode === 1 ? 1 / 3 : event.deltaMode === 2 ? 8 : 1 / 100;
      wheel.current.x += event.deltaX * scale;
      wheel.current.y += event.deltaY * scale;
      const x = Math.trunc(wheel.current.x);
      const y = Math.trunc(wheel.current.y);
      wheel.current.x -= x;
      wheel.current.y -= y;
      if (x || y)
        sendInput({
          type: "scroll",
          x: Math.max(-100, Math.min(100, x)),
          y: Math.max(-100, Math.min(100, y)),
        });
    };
    target.addEventListener("wheel", onWheel, { passive: false });
    return () => target.removeEventListener("wheel", onWheel);
  }, [sendInput]);

  const point = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    const target = event.currentTarget;
    return imagePoint(
      event.clientX,
      event.clientY,
      target.getBoundingClientRect(),
      target.width,
      target.height,
    );
  };
  const syncModifiers = (
    event: {
      ctrlKey: boolean;
      altKey: boolean;
      metaKey: boolean;
      shiftKey: boolean;
    },
    currentCode?: string,
  ) => {
    for (const [prefix, down] of [
      ["Control", event.ctrlKey],
      ["Alt", event.altKey],
      ["Meta", event.metaKey],
      ["Shift", event.shiftKey],
    ] as const) {
      if (currentCode?.startsWith(prefix)) continue;
      const codes = [`${prefix}Left`, `${prefix}Right`];
      if (down && !codes.some((code) => pressed.current.has(code))) {
        pressed.current.add(codes[0]);
        sendInput({ type: "key", code: codes[0], down: true });
      } else if (!down) {
        for (const code of codes)
          if (pressed.current.delete(code))
            sendInput({ type: "key", code, down: false });
      }
    }
  };
  const captureControl = (target: HTMLCanvasElement) => {
    if (!canControl || frameRevision.current === null || !input.current) return false;
    target.focus({ preventScroll: true });
    if (!captured.current) pressed.current.clear();
    captured.current = true;
    setInputCaptured(true);
    return true;
  };
  const pointerDown = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    const position = point(event);
    const button = remoteButton(event.button);
    if (!position || !button || !captureControl(event.currentTarget)) return;
    event.preventDefault();
    capturedPointers.current.add(event.pointerId);
    event.currentTarget.setPointerCapture(event.pointerId);
    syncModifiers(event);
    sendInput({ type: "pointer_move", ...position });
    sendInput({ type: "pointer_button", button, down: true });
  };
  const key = (event: ReactKeyboardEvent<HTMLCanvasElement>, down: boolean) => {
    if (!captured.current) return;
    // Esc exits capture locally so keyboard-only users can always reach the toolbar.
    if (event.code === "Escape") {
      event.preventDefault();
      release();
      event.currentTarget.blur();
      return;
    }
    if (
      !canControl ||
      event.isDefaultPrevented() ||
      event.nativeEvent.isComposing ||
      !supportedKey(event.code)
    )
      return;
    event.preventDefault();
    syncModifiers(event, event.code);
    if (down) {
      pressed.current.add(event.code);
    } else {
      if (!pressed.current.delete(event.code)) return;
    }
    sendInput({ type: "key", code: event.code, down });
    // macOS may not emit key-up for shortcuts while Command is held.
    if (!down && (event.code === "MetaLeft" || event.code === "MetaRight"))
      release();
  };
  const disconnect = async () => {
    release();
    setBusy(true);
    try {
      await command("disconnect_remote", { id });
      await refresh();
    } catch (failure) {
      setError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  };
  const manualClipboard = async (action: "get" | "set", isCurrent: () => boolean) => {
    if (action === "get") {
      const value = await command<string>("remote_clipboard_get", { id });
      if (isCurrent()) {
        setText(value);
        setClipboardMessage("已读取远端剪贴板文字");
      }
    } else {
      await command("remote_clipboard_set", { id, text });
      if (isCurrent()) setClipboardMessage("已发送到远端剪贴板，请在远端手动粘贴");
    }
  };
  const clipboardAction = async (action: "get" | "set" | "paste" | "copy") => {
    release();
    const sequence = ++operationSequence.current;
    const isCurrent = () => sequence === operationSequence.current
      && operationScope.current.id === id && operationScope.current.generation === generation;
    setBusy(true);
    setError(null);
    setClipboardMessage("");
    setCurrentOperation(null);
    if (action === "get") setText("");
    try {
      if (action === "copy") {
        await navigator.clipboard.writeText(text);
        if (isCurrent()) setClipboardMessage("已复制到本机剪贴板");
        return;
      }
      if (action !== "get" && new TextEncoder().encode(text).byteLength > MAX_CLIPBOARD_BYTES) {
        throw new Error("文字最多支持 64 KiB");
      }
      let value: RemoteOperation;
      if (action === "paste") {
        if (!guardedInputAvailable || !pasteTarget) throw new Error("请重新打开面板，确认远端粘贴窗口");
        value = await withLease("input_paste", {
          text,
          expectedWindowId: pasteTarget.windowId,
          expectedFocusVersion: pasteTarget.focusVersion,
          multilinePolicy: allowMultiline ? "allow" : "reject",
        }, sequence);
      } else {
        if (!operationSupported) {
          await manualClipboard(action, isCurrent);
          return;
        }
        value = action === "get"
          ? await runOperation("clipboard_read", { maxCharacters: 65536 })
          : await runOperation("clipboard_write", { requestId: crypto.randomUUID(), text });
        if (!isCurrent() || value.sessionId !== id || value.sessionGeneration !== generation) return;
        // Only a native rejection before applying the operation permits switching channels.
        if (value.status === "failed" && value.error?.code === "unsupported"
            && value.completedStage === "remote_received" && value.result?.inputState === "unchanged") {
          await manualClipboard(action, isCurrent);
          return;
        }
      }
      if (!isCurrent()) return;
      recordOperation(value, sequence);
      if (value.status === "succeeded") {
        if (action === "get") setText(typeof value.result?.text === "string" ? value.result.text : "");
        setClipboardMessage(action === "set" ? "远端剪贴板已接收并校验，请在远端手动粘贴" : operationLabel(value));
      } else if (value.status === "failed") {
        setError(operationLabel(value));
      }
    } catch (failure) {
      if (isCurrent()) setError(errorMessage(failure));
    } finally {
      if (isCurrent()) setBusy(false);
    }
  };
  const shortcut = async (keys: string[]) => {
    const sequence=++operationSequence.current;
    release();setBusy(true);setError(null);setCurrentOperation(null);
    try {
      const fresh=await runOperation("session_state");
      if(sequence!==operationSequence.current)return;
      const target=(fresh.result as RemoteObservation | null)?.foreground?.foregroundWindow;
      if(!target)throw new Error("远端前台窗口未知，无法发送快捷键");
      recordOperation(await withLease("input_key",{keys,expectedWindowId:target.windowId,expectedFocusVersion:target.focusVersion},sequence),sequence);
    }catch(failure){if(sequence===operationSequence.current)setError(errorMessage(failure));}finally{if(sequence===operationSequence.current)setBusy(false);}
  };
  const closeClipboard = () => {
    clipboardObservation.current++;
    setClipboardOpen(false);
    setClipboardTarget(null);
  };
  const toggleClipboard = async () => {
    release();
    if (clipboardOpen) {
      closeClipboard();
      return;
    }
    setClipboardOpen(true);
    setClipboardTarget(null);
    if (!guardedInputAvailable) return;
    const sequence = ++clipboardObservation.current;
    try {
      const fresh = await runOperation("session_state");
      if (sequence !== clipboardObservation.current || fresh.status !== "succeeded"
          || fresh.sessionId !== operationScope.current.id
          || fresh.sessionGeneration !== operationScope.current.generation) return;
      setObservation((previous) => newerOperation(previous, fresh, id, generation));
      const target = (fresh.result as RemoteObservation | null)?.foreground?.foregroundWindow;
      if (target) setClipboardTarget({ id, generation, window: target });
    } catch {
      // Manual clipboard exchange remains available without a verified target.
    }
  };
  const stopControl=()=>{
    operationSequence.current++;release();canvas.current?.blur();setBusy(false);
    const lease=activeLease.current;activeLease.current=null;
    setClipboardMessage("已取消本机后续输入；已发生的操作请查询回执。");
    if(lease)void command<RemoteOperation>("remote_operation",{id:lease.id,action:"control_release",args:{sessionId:lease.id,sessionGeneration:lease.generation,controlLeaseId:lease.leaseId,requestId:crypto.randomUUID()}}).then(value=>{
      if(value.status!=="succeeded")setError("已请求释放，远端尚未确认；请观察输入状态。");
    }).catch(()=>setError("释放请求未获确认；请观察远端输入状态。"));
  };
  const queryOperation=async()=>{
    if(!currentOperation?.operationId)return;
    const sequence=operationSequence.current;
    try{recordOperation(await runOperation("operation_get",{operationId:currentOperation.operationId}),sequence);}catch(failure){if(sequence===operationSequence.current)setError(errorMessage(failure));}
  };

  return (
    <main className="remote-viewer">
      <header className="remote-toolbar">
        <button className="button quiet" data-testid="remote-return-main" onClick={()=>{release();void command("show_main_window");}}>返回主窗口</button>
        <div className="remote-viewer-peer">
          <Monitor size={18} />
          <span>
            <strong>{session?.peer_name || "远程控制"}</strong>
            <small>
              {session?.peer_address ||
                (desktop ? "正在检查会话…" : "桌面应用预览")}
            </small>
          </span>
        </div>
        <label className="remote-display-select">
          <span className="sr-only">远端显示器</span>
          <select
            aria-label="远端显示器"
            value={session?.display_id || ""}
            disabled={!active || busy || !!pendingDisplay}
            onChange={async (event) => {
              release();
              setBusy(true);
              setFrameSize(null);
              setPendingDisplay(event.target.value);
              try {
                await command("select_remote_display", {
                  id,
                  displayId: event.target.value,
                });
                await refresh();
              } catch (failure) {
                setPendingDisplay(null);
                setError(errorMessage(failure));
              } finally {
                setBusy(false);
              }
            }}
          >
            {!session?.displays.length && <option value="">等待显示器</option>}
            {session?.displays.map((display) => (
              <option key={display.id} value={display.id}>
                {display.name}
                {display.is_primary ? " · 主屏" : ""} ({display.width}×
                {display.height})
              </option>
            ))}
          </select>
        </label>
        <button
          className="button quiet"
          onClick={() => setFit(!fit)}
          aria-pressed={!fit}
        >
          {fit ? "原始比例" : "适应窗口"}
        </button>
        <button
          className="button quiet"
          disabled={!desktop}
          onClick={async () => {
            release();
            try {
              const window = getCurrentWindow();
              const next = !(await window.isFullscreen());
              await window.setFullscreen(next);
              setFullscreen(next);
            } catch (failure) {
              setError(errorMessage(failure));
            }
          }}
        >
          <Maximize2 size={15} />
          {fullscreen ? "退出全屏" : "全屏"}
        </button>
        <button
          className="button quiet"
          disabled={!active || busy}
          onClick={()=>void toggleClipboard()}
          aria-expanded={clipboardOpen}
        >
          <Clipboard size={15} />
          文字剪贴板
        </button>
        <button
          className="button danger"
          disabled={!desktop || busy || ended}
          onClick={() => void disconnect()}
        >
          <Unplug size={15} />
          断开
        </button>
      </header>
      <section className="remote-operation-bar" aria-label="远端输入目标与操作状态" data-testid="remote-operation-status">
        <div>会话 {id.slice(0,8)} · 代次 {generation.slice(0,8)||"旧协议"} · 输入目的端：{inputCaptured ? "远端" : "本机"} · 控制者：{observed?.controller||"人工协作 / 未持有租约"}</div>
        <div>远端前台：{foreground?.title||"未知"} {foreground?.className?`（${foreground.className}）`:""} · 更新：{observation?new Date(observation.observedAt).toLocaleTimeString():"未知"}</div>
        {observed?.inputState==="input_state_unknown"&&<p role="alert">输入状态不确定。请在被控端断开会话、检查键鼠后确认恢复。</p>}
        <div className="remote-actions">
          <button disabled={!canControl} data-testid="remote-control" onClick={() => { if (canvas.current) captureControl(canvas.current); }}>控制远端</button>
          <button onClick={stopControl} data-testid="remote-release">释放控制</button>
          {[["Win+R",["Win","R"]],["Alt+Tab",["Alt","Tab"]],["Ctrl+V",["Ctrl","V"]],["Esc",["Escape"]]].map(([label,keys])=><button key={label as string} disabled={!active||busy||!guardedInputAvailable} aria-label={`发送远端 ${label}`} onClick={()=>void shortcut(keys as string[])}>{label}</button>)}
          <small>Cmd 键映射为远端 Win；Ctrl 是远端 Ctrl。快捷键不会自动重试。</small>
        </div>
        {currentOperation&&<div role="status">{operationLabel(currentOperation)} · {currentOperation.completedStage}
          {currentOperation.operationId&&<button disabled={busy} onClick={()=>void queryOperation()}>查询操作</button>}
        </div>}
        <details><summary>操作时间线（{operationHistory.length}）</summary><ol>{operationHistory.map((entry,index)=><li key={`${entry.operationId}-${index}`}>{new Date(entry.observedAt).toLocaleTimeString()} · {operationLabel(entry)} · {entry.completedStage} · {entry.operationId}</li>)}</ol></details>
      </section>
      {session?.collaboration && (
        <RemoteParticipants participants={session.participants ?? []} />
      )}
      {session?.notice && (
        <div className="remote-viewer-notice" role="status">
          {session.notice}
        </div>
      )}
      {(error || statusError) && (
        <div className="remote-viewer-error" role="alert">
          <span>{statusError || error}</span>
          <button aria-label="关闭错误提示" onClick={() => setError(null)}>
            <X size={16} />
          </button>
        </div>
      )}
      <div className={`remote-workspace ${clipboardOpen ? "clipboard-visible" : ""}`} >
      <aside className="remote-side-slot" aria-label="远端工作侧栏">
      {clipboardOpen ? (
        <section className="remote-clipboard" aria-label="文字剪贴板">
          <label htmlFor="remote-clipboard-text">
            文字内容{" "}
            <small>仅主动发送或读取；中文、emoji 与换行通过剪贴板传递。</small>
          </label>
          <textarea
            id="remote-clipboard-text"
            value={text}
            onChange={(event) => setText(event.target.value)}
            placeholder="输入要发送到远端的文字，或点击读取远端剪贴板"
            spellCheck={false}
          />
          {guardedInputAvailable ? (
            <p>粘贴目标：{pasteTarget ? pasteTarget.title || "远端前台窗口" : "待确认，请在目标窗口就绪后重新打开面板"}</p>
          ) : (
            <p>远端支持手动剪贴板读写，请在远端窗口手动粘贴。</p>
          )}
          {guardedInputAvailable && pasteTarget && (
            <label><input type="checkbox" checked={allowMultiline} onChange={e=>setAllowMultiline(e.target.checked)}/>允许多行粘贴；终端可能直接执行其中的命令</label>
          )}
          <div className="remote-actions">
            <button
              className="button secondary"
              disabled={!active || busy}
              onClick={() => void clipboardAction("get")}
            >
              读取远端剪贴板
            </button>
            <button
              className="button secondary"
              disabled={!active || busy}
              onClick={() => void clipboardAction("set")}
            >
              发送到远端剪贴板
            </button>
            <button
              className="button primary"
              disabled={!canControl || !text || !guardedInputAvailable || !pasteTarget}
              onClick={() => void clipboardAction("paste")}
            >
              发送文字并粘贴
            </button>
            <button
              className="button quiet"
              disabled={busy || !text}
              onClick={() => void clipboardAction("copy")}
            >
              复制到本机
            </button>
            <button
              className="button quiet"
              disabled={busy}
              onClick={() => {
                closeClipboard();
                setText("");
                setClipboardMessage("");
                setAllowMultiline(false);
              }}
            >
              关闭并清空
            </button>
          </div>
          {clipboardMessage && <p role="status">{clipboardMessage}</p>}
        </section>
      ) : <p className="remote-side-hint">文字剪贴板使用固定侧栏。输入前请核对远端窗口。</p>}
      </aside>
      <div className="remote-viewport">
        <div className={`remote-screen-stage ${fit ? "fit" : "actual"}`}>
          <canvas
            ref={canvas}
            className={
              frameSize && active ? "remote-screen" : "remote-screen is-empty"
            }
            tabIndex={canControl ? 0 : -1}
            aria-label="远端屏幕。点击进入键鼠控制，按 Escape 释放键鼠返回本机。"
            role="img"
            style={
              !fit && frameSize
                ? { width: frameSize.width, height: frameSize.height }
                : undefined
            }
            onContextMenu={(event) => event.preventDefault()}
            onKeyDown={(event) => key(event, true)}
            onKeyUp={(event) => key(event, false)}
            onBlur={release}
            onPointerDown={pointerDown}
            onPointerMove={(event) => {
              if (canControl && captured.current) {
                const position = point(event);
                if (position) sendInput({ type: "pointer_move", ...position });
              }
            }}
            onPointerUp={(event) => {
              if (!capturedPointers.current.has(event.pointerId)) return;
              const button = remoteButton(event.button);
              if (button)
                sendInput({
                  type: "pointer_button",
                  button,
                  down: false,
                });
              if (event.buttons === 0) {
                capturedPointers.current.delete(event.pointerId);
                if (event.currentTarget.hasPointerCapture(event.pointerId))
                  event.currentTarget.releasePointerCapture(event.pointerId);
              }
            }}
            onPointerCancel={release}
            onLostPointerCapture={(event) => {
              if (capturedPointers.current.delete(event.pointerId)) release();
            }}
          />
          {(!frameSize || !active) && (
            <div className="remote-viewer-empty" role="status">
              <Monitor size={38} />
              <h1>
                {!desktop
                  ? "请使用 FileMaster 桌面端"
                  : ended
                    ? "远程控制已结束"
                    : "正在等待远端画面…"}
              </h1>
              <p>
                {ended
                  ? status?.error || "如需继续，请在主窗口重新输入密码连接。"
                  : "画面就绪后，点击屏幕即可控制键鼠。"}
              </p>
            </div>
          )}
        </div>
      </div>
      </div>
      <footer className="remote-viewer-footer">
        <span>
          <i className={`status-dot ${active ? "green" : ""}`} />
          {active ? "已连接" : ended ? "已断开" : "等待连接"}
          {frameSize && active
            ? ` · ${frameSize.width} × ${frameSize.height}`
            : ""}
        </span>
        <span>点击画面控制 · Esc 释放键鼠 · 关闭窗口断开</span>
        <button
          disabled={!canControl}
          onClick={() => {
            void shortcut(["Escape"]);
          }}
        >
          发送 Esc
        </button>
      </footer>
    </main>
  );
}
