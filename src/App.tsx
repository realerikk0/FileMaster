import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useReducer, useRef, useState } from "react";
import type { FormEvent, MouseEvent } from "react";
import { version as appVersion } from "../package.json";
import { convertFileSrc } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { listen } from "@tauri-apps/api/event";
import {
  Check,
  ChevronDown,
  ChevronUp,
  CircleAlert,
  Copy,
  FileUp,
  Files,
  Folder,
  FolderOpen,
  HelpCircle,
  History,
  Link2,
  LoaderCircle,
  MessageSquare,
  Monitor,
  Plus,
  RefreshCw,
  ScanLine,
  Search,
  Send,
  Settings2,
  ShieldCheck,
  Unplug,
  Wifi,
  X,
} from "lucide-react";
import { command, desktop, errorMessage, previewSnapshot } from "./bridge";
import type {
  ChatMessage,
  ConversationPage,
  DeviceView,
  PeerView,
  ReceiveCompleted,
  Settings,
  Snapshot,
  TaskView,
} from "./types";
import {
  chatTextError,
  createOperationId,
  deviceStatus,
  dropInsideConversation,
  mergeById,
  mergeMessages,
  shortTime,
  visibleDevices,
} from "./chat";
import { mergeSettingsDraft } from "./settings";
import { ChatTimeline } from "./ChatTimeline";
import { useContextMenu } from "./ContextMenu";
import type { ContextMenuItem } from "./ContextMenu";
import { SettingsPage } from "./SettingsPage";
import type { SettingsSaveResult } from "./SettingsPage";
import { HistoryPage } from "./HistoryPage";
import { IconButton, mainViewIsVisible, Modal } from "./ui";
import { ReceiveNotifications } from "./ReceiveNotifications";
import { emptyReceiveInbox, receiveInboxReducer } from "./receiveInbox";
import { HelpGuide } from "./HelpGuide";
import { RemotePage, RemoteSessionBanner } from "./RemotePage";
import { useRemoteStatus } from "./useRemoteStatus";
import "./chat.css";

type Panel = "settings" | "history" | "remote" | null;
type PairingCode = { code: string; expires_at: number };
type PairingCodeStatus = { active: boolean; attempts_remaining: number; exhausted?: boolean };
type ScreenshotPreview = {
  id: string;
  peer_device_id: string;
  path: string;
  width: number;
  height: number;
};
type Feedback = { message: string; error: boolean };
type FailedFileSend = { id: string; paths: string[]; error: string };
const emptyConversation = (): ConversationPage => ({
  messages: [],
  tasks: [],
  next_cursor: null,
  read_through: 0,
});

function App() {
  const { openContextMenu, closeContextMenu } = useContextMenu();
  const remote = useRemoteStatus();
  const [snapshot, setSnapshot] = useState<Snapshot | null>(
    desktop ? null : previewSnapshot,
  );
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selectedRef = useRef<string | null>(null);
  selectedRef.current = selectedId;
  const [query, setQuery] = useState("");
  const [details, setDetails] = useState(false);
  const [menu, setMenu] = useState(false);
  const [panel, setPanel] = useState<Panel>(null);
  const [helpSection, setHelpSection] = useState<
    "start" | "troubleshooting" | null
  >(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());
  const busyRef = useRef(new Set<string>());
  const [toast, setToast] = useState<Feedback | null>(null);
  const [bridgeError, setBridgeError] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [preparing, setPreparing] = useState<Record<string, number>>({});
  const [failedFiles, setFailedFiles] = useState<
    Record<string, FailedFileSend[]>
  >({});
  const [conversation, setConversation] =
    useState<ConversationPage>(emptyConversation);
  const conversationOwner = useRef<string | null>(null);
  const [conversationError, setConversationError] = useState<string | null>(
    null,
  );
  const [loadingConversation, setLoadingConversation] = useState(false);
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const pagedEarlier = useRef(false);
  const conversationPoll = useRef(false);
  const conversationEpoch = useRef(0);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const draftsRef = useRef<Record<string, string>>({});
  const draftTimers = useRef(new Map<string, number>());
  const draftWrites = useRef(new Map<string, Promise<unknown>>());
  const pendingTexts = useRef(new Map<string, { id: string; text: string }>());
  const [addOpen, setAddOpen] = useState(false);
  const [address, setAddress] = useState("");
  const [pendingPeer, setPendingPeer] = useState<PeerView | null>(null);
  const [code, setCode] = useState("");
  const [connectError, setConnectError] = useState<string | null>(null);
  const [codeOpen, setCodeOpen] = useState(false);
  const [pairingCode, setPairingCode] = useState<PairingCode | null>(null);
  const [now, setNow] = useState(Date.now());
  const codeGeneration = useRef(0);
  const codeWork = useRef<Promise<unknown>>(Promise.resolve());
  const [codeLoading, setCodeLoading] = useState(false);
  const [pairingCodeStatus, setPairingCodeStatus] =
    useState<PairingCodeStatus | null>(null);
  const [pairingStatusError, setPairingStatusError] = useState(false);
  const [screenshot, setScreenshot] = useState<ScreenshotPreview | null>(null);
  const [confirmCancel, setConfirmCancel] = useState<TaskView | null>(null);
  const [confirmUnpair, setConfirmUnpair] = useState<DeviceView | null>(null);
  const [receiveInbox, dispatchReceive] = useReducer(
    receiveInboxReducer,
    emptyReceiveInbox,
  );
  const chatRef = useRef<HTMLElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const polling = useRef(false);
  const mounted = useRef(true);
  const devices = snapshot?.devices ?? [];
  const devicesRef = useRef(devices);
  devicesRef.current = devices;
  const selected =
    devices.find((device) => device.peer.device_id === selectedId) ?? null;
  const selectedDraft = selectedId
    ? (drafts[selectedId] ?? selected?.draft ?? "")
    : "";
  const canUseConversation =
    desktop &&
    !!selected &&
    selected.paired &&
    selected.status !== "incompatible" &&
    selected.status !== "pairing_required" &&
    !bridgeError;
  const canUseConversationRef = useRef(false);
  canUseConversationRef.current = canUseConversation;
  useEffect(() => closeContextMenu(), [selectedId, panel, closeContextMenu]);

  const notify = useCallback(
    (message: string, error = false) => setToast({ message, error }),
    [],
  );
  const refresh = useCallback(async () => {
    if (!desktop || polling.current) return;
    polling.current = true;
    try {
      const value = await command<Snapshot>("get_snapshot");
      if (!mounted.current) return;
      setSnapshot(value);
      setBridgeError(null);
      const initial: Record<string, string> = {};
      for (const device of value.devices ?? []) {
        if (!(device.peer.device_id in draftsRef.current))
          initial[device.peer.device_id] = device.draft;
      }
      if (Object.keys(initial).length) {
        draftsRef.current = { ...draftsRef.current, ...initial };
        setDrafts(draftsRef.current);
      }
    } catch (error) {
      if (mounted.current) setBridgeError(errorMessage(error));
    } finally {
      polling.current = false;
    }
  }, []);
  useEffect(() => {
    mounted.current = true;
    void refresh();
    const timer = window.setInterval(() => void refresh(), 1000);
    return () => {
      mounted.current = false;
      window.clearInterval(timer);
    };
  }, [refresh]);
  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(
      () => setToast(null),
      toast.error ? 9000 : 4000,
    );
    return () => window.clearTimeout(timer);
  }, [toast]);

  const run = useCallback(
    async (
      key: string,
      action: () => Promise<unknown>,
      success?: string,
    ): Promise<boolean> => {
      if (busyRef.current.has(key)) return false;
      busyRef.current.add(key);
      setBusy(new Set(busyRef.current));
      try {
        await action();
        await refresh();
        if (success) notify(success);
        return true;
      } catch (error) {
        notify(errorMessage(error), true);
        return false;
      } finally {
        busyRef.current.delete(key);
        if (mounted.current) setBusy(new Set(busyRef.current));
      }
    },
    [notify, refresh],
  );

  const saveDraft = useCallback(
    (deviceId: string, text: string) => {
      const previous = draftWrites.current.get(deviceId) ?? Promise.resolve();
      const next = previous
        .catch(() => {})
        .then(() => command("save_draft", { deviceId, text }));
      draftWrites.current.set(deviceId, next);
      void next.catch((error) =>
        notify(`草稿保存失败：${errorMessage(error)}`, true),
      );
    },
    [notify],
  );
  const changeDraft = useCallback(
    (deviceId: string, text: string, immediate = false) => {
      if (pendingTexts.current.get(deviceId)?.text !== text)
        pendingTexts.current.delete(deviceId);
      draftsRef.current = { ...draftsRef.current, [deviceId]: text };
      setDrafts(draftsRef.current);
      window.clearTimeout(draftTimers.current.get(deviceId));
      if (immediate) saveDraft(deviceId, text);
      else
        draftTimers.current.set(
          deviceId,
          window.setTimeout(() => {
            draftTimers.current.delete(deviceId);
            saveDraft(deviceId, text);
          }, 250),
        );
    },
    [saveDraft],
  );
  useEffect(
    () => () => {
      for (const [deviceId, timer] of draftTimers.current) {
        window.clearTimeout(timer);
        saveDraft(deviceId, draftsRef.current[deviceId] ?? "");
      }
    },
    [saveDraft],
  );

  const loadConversation = useCallback(
    async (
      deviceId: string,
      initial = false,
      epoch = conversationEpoch.current,
    ) => {
      if (!desktop || (!initial && conversationPoll.current)) return;
      conversationPoll.current = true;
      try {
        const page = await command<ConversationPage>("get_conversation", {
          deviceId,
          before: null,
          limit: 50,
        });
        if (
          selectedRef.current !== deviceId ||
          epoch !== conversationEpoch.current
        )
          return;
        conversationOwner.current = deviceId;
        setConversation((previous) => ({
          messages: initial
            ? page.messages
            : mergeMessages(previous.messages, page.messages),
          tasks: initial ? page.tasks : mergeById(previous.tasks, page.tasks),
          next_cursor:
            initial || !pagedEarlier.current
              ? page.next_cursor
              : previous.next_cursor,
          read_through: initial
            ? page.read_through
            : Math.max(previous.read_through, page.read_through),
        }));
        setConversationError(null);
      } catch (error) {
        if (
          selectedRef.current === deviceId &&
          epoch === conversationEpoch.current
        )
          setConversationError(errorMessage(error));
      } finally {
        if (epoch === conversationEpoch.current) {
          conversationPoll.current = false;
          if (selectedRef.current === deviceId) setLoadingConversation(false);
        }
      }
    },
    [],
  );
  useEffect(() => {
    const epoch = ++conversationEpoch.current;
    conversationPoll.current = false;
    conversationOwner.current = null;
    setConversation(emptyConversation());
    setConversationError(null);
    pagedEarlier.current = false;
    setLoadingEarlier(false);
    if (!selectedId) return;
    setLoadingConversation(true);
    void loadConversation(selectedId, true, epoch);
    const timer = window.setInterval(
      () => void loadConversation(selectedId, false, epoch),
      1500,
    );
    inputRef.current?.focus();
    return () => {
      window.clearInterval(timer);
      if (conversationEpoch.current === epoch) conversationEpoch.current += 1;
    };
  }, [selectedId, loadConversation]);
  useEffect(() => {
    if (
      !selectedId ||
      !desktop ||
      !selected?.unread_count ||
      loadingConversation ||
      conversationError ||
      !conversation.read_through ||
      conversationOwner.current !== selectedId
    )
      return;
    const epoch = conversationEpoch.current;
    const through = conversation.read_through;
    let frame: number | undefined;
    const mark = () => {
      if (frame !== undefined) window.cancelAnimationFrame(frame);
      // Wait until React has painted the loaded conversation and modal changes.
      frame = window.requestAnimationFrame(() => {
        if (
          selectedRef.current !== selectedId ||
          conversationEpoch.current !== epoch ||
          conversationOwner.current !== selectedId ||
          !document.hasFocus() ||
          !mainViewIsVisible()
        )
          return;
        void command("mark_conversation_read", {
          deviceId: selectedId,
          through,
        }).catch(() => {});
      });
    };
    const root = document.getElementById("root");
    const observer = new MutationObserver(mark);
    if (root)
      observer.observe(root, {
        attributes: true,
        attributeFilter: ["aria-hidden"],
      });
    mark();
    window.addEventListener("focus", mark);
    document.addEventListener("visibilitychange", mark);
    return () => {
      observer.disconnect();
      if (frame !== undefined) window.cancelAnimationFrame(frame);
      window.removeEventListener("focus", mark);
      document.removeEventListener("visibilitychange", mark);
    };
  }, [
    selectedId,
    selected?.unread_count,
    conversation,
    loadingConversation,
    conversationError,
  ]);
  const earlier = async () => {
    const deviceId = selectedId;
    if (!deviceId || !conversation.next_cursor || loadingEarlier) return;
    setLoadingEarlier(true);
    const epoch = conversationEpoch.current;
    try {
      const page = await command<ConversationPage>("get_conversation", {
        deviceId,
        before: conversation.next_cursor,
        limit: 50,
      });
      if (
        selectedRef.current !== deviceId ||
        epoch !== conversationEpoch.current
      )
        return;
      pagedEarlier.current = true;
      setConversation((previous) => ({
        messages: mergeMessages(page.messages, previous.messages),
        tasks: mergeById(page.tasks, previous.tasks),
        next_cursor: page.next_cursor,
        read_through: Math.max(previous.read_through, page.read_through),
      }));
    } catch (error) {
      notify(errorMessage(error), true);
    } finally {
      if (
        selectedRef.current === deviceId &&
        epoch === conversationEpoch.current
      )
        setLoadingEarlier(false);
    }
  };

  const sendPaths = useCallback(
    async (deviceId: string, paths: string[], rememberFailure = true) => {
      if (!paths.length) return false;
      setPreparing((current) => ({
        ...current,
        [deviceId]: (current[deviceId] ?? 0) + 1,
      }));
      try {
        await command("send_paths", { deviceId, paths });
        await refresh();
        if (selectedRef.current === deviceId) await loadConversation(deviceId);
        return true;
      } catch (error) {
        const failure = {
          id: createOperationId(),
          paths,
          error: errorMessage(error),
        };
        if (rememberFailure)
          setFailedFiles((current) => ({
            ...current,
            [deviceId]: [...(current[deviceId] ?? []), failure],
          }));
        notify(`文件未发送：${failure.error}`, true);
        return false;
      } finally {
        setPreparing((current) => ({
          ...current,
          [deviceId]: Math.max(0, (current[deviceId] ?? 1) - 1),
        }));
      }
    },
    [refresh, loadConversation, notify],
  );
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    void getCurrentWebview()
      .onDragDropEvent((event) => {
        const payload = event.payload;
        if (payload.type === "leave") {
          setDragging(false);
          return;
        }
        const scale = window.devicePixelRatio || 1;
        const hit = document.elementFromPoint(
          payload.position.x / scale,
          payload.position.y / scale,
        );
        const inside =
          !!selectedRef.current &&
          canUseConversationRef.current &&
          mainViewIsVisible() &&
          !!hit &&
          !!chatRef.current?.contains(hit) &&
          dropInsideConversation(
            payload.position,
            chatRef.current?.getBoundingClientRect() ?? null,
            scale,
          );
        setDragging(
          (payload.type === "enter" || payload.type === "over") && inside,
        );
        if (payload.type === "drop" && inside && selectedRef.current)
          void sendPaths(selectedRef.current, payload.paths);
      })
      .then((unlisten) => {
        if (disposed) unlisten();
        else stop = unlisten;
      })
      .catch((error) => notify(errorMessage(error), true));
    return () => {
      disposed = true;
      stop?.();
    };
  }, [sendPaths, notify]);
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    void listen<ReceiveCompleted>("receive-completed", (event) => {
      if (!disposed) {
        dispatchReceive({ type: "received", completion: event.payload });
        void refresh();
      }
    })
      .then((unlisten) => {
        if (disposed) unlisten();
        else stop = unlisten;
      })
      .catch((error) => notify(errorMessage(error), true));
    return () => {
      disposed = true;
      stop?.();
    };
  }, [notify, refresh]);
  useEffect(() => {
    if (!menu) return;
    const close = (event: PointerEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) setMenu(false);
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMenu(false);
    };
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", key);
    };
  }, [menu]);
  useEffect(() => {
    if (!codeOpen) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [codeOpen]);

  useEffect(() => {
    if (!codeOpen || !pairingCode || codeLoading || !desktop) return;
    const generation = codeGeneration.current;
    let disposed = false;
    let checking = false;
    const check = async () => {
      if (checking) return;
      checking = true;
      try {
        const value = await command<PairingCodeStatus>(
          "get_pairing_code_status",
        );
        if (!disposed && generation === codeGeneration.current) {
          setPairingCodeStatus(value);
          setPairingStatusError(false);
        }
      } catch {
        if (!disposed && generation === codeGeneration.current)
          setPairingStatusError(true);
      } finally {
        checking = false;
      }
    };
    void check();
    const timer = window.setInterval(() => void check(), 1000);
    return () => {
      disposed = true;
      window.clearInterval(timer);
    };
  }, [codeOpen, pairingCode, codeLoading]);

  const selectDevice = (deviceId: string) => {
    setSelectedId(deviceId);
    setMenu(false);
    const device = devices.find(
      (candidate) => candidate.peer.device_id === deviceId,
    );
    if (device?.paired && device.status !== "incompatible")
      void run(`reconnect:${deviceId}`, () =>
        command("reconnect_device", { deviceId }),
      );
  };
  const pick = async (directory: boolean) => {
    const deviceId = selectedId;
    if (!deviceId) return;
    const origin=document.activeElement instanceof HTMLElement?document.activeElement:null;
    await run("pick", async () => {
      const result = await open({
        directory,
        multiple: true,
        title: directory ? "选择要发送的文件夹" : "选择要发送的文件",
      });
      await getCurrentWindow().setFocus();
      if (result) await sendPaths(deviceId, Array.isArray(result) ? result : [result]);
      else origin?.focus({preventScroll:true});
    });
  };
  const sendText = async (retry?: ChatMessage) => {
    const deviceId = retry?.peer_device_id ?? selectedId;
    if (!deviceId) return;
    const text = retry?.text ?? draftsRef.current[deviceId] ?? "";
    const error = chatTextError(text);
    if (error) {
      notify(error, true);
      return;
    }
    const failed = conversation.messages
      .filter(
        (message) =>
          message.peer_device_id === deviceId &&
          message.state === "failed" &&
          message.text === text,
      )
      .sort((a, b) => b.sequence - a.sequence)[0];
    const previous = pendingTexts.current.get(deviceId);
    const id =
      retry?.id ??
      (previous?.text === text ? previous.id : failed?.id) ??
      createOperationId();
    pendingTexts.current.set(deviceId, { id, text });
    if (busyRef.current.has(`compose:${deviceId}`)) return;
    const epoch = conversationEpoch.current;
    const success = await run(
      retry ? `text:${id}` : `compose:${deviceId}`,
      async () => {
        const message = await command<ChatMessage>("send_text", {
          deviceId,
          id,
          text,
        });
        if (
          selectedRef.current === deviceId &&
          conversationEpoch.current === epoch &&
          conversationOwner.current === deviceId
        ) {
          setConversation((previous) => ({
            ...previous,
            messages: mergeMessages(previous.messages, [message]),
          }));
        }
      },
    );
    if (success) {
      pendingTexts.current.delete(deviceId);
      if (draftsRef.current[deviceId] === text) changeDraft(deviceId, "", true);
    }
    if (selectedRef.current === deviceId) await loadConversation(deviceId);
  };
  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      notify("已复制");
    } catch {
      notify("无法访问剪贴板，请手动复制", true);
    }
  };
  const showAdd = (target?: DeviceView) => {
    setAddress(target?.peer.address ?? "");
    setPendingPeer(target ?? null);
    setCode("");
    setConnectError(null);
    setAddOpen(true);
    setMenu(false);
  };
  const connect = async (event: FormEvent) => {
    event.preventDefault();
    if (!address.trim() || busy.has("connect")) return;
    setConnectError(null);
    await run("connect", async () => {
      try {
        const peer = pendingPeer
          ? await command<PeerView>("pair_device", {
              address: address.trim(),
              code,
            })
          : await command<PeerView>("connect_peer", {
              address: address.trim(),
            });
        if (peer.status === "pairing_required") {
          setPendingPeer(peer);
          return;
        }
        if (peer.status !== "ready")
          throw new Error(peer.error || "设备尚未就绪，请检查连接与版本");
        await refresh();
        selectDevice(peer.peer.device_id);
        setAddOpen(false);
        setCode("");
      } catch (error) {
        setConnectError(errorMessage(error));
        throw error;
      }
    });
  };
  const generateCode = async () => {
    const generation = ++codeGeneration.current;
    setCodeOpen(true);
    setCodeLoading(true);
    setPairingCodeStatus(null);
    setPairingStatusError(false);
    setMenu(false);
    setPairingCode(null);
    const work = codeWork.current
      .catch(() => {})
      .then(async () => {
        if (generation !== codeGeneration.current) return;
        await run("pair-code", async () => {
          const value = await command<PairingCode>("create_pairing_code");
          if (generation !== codeGeneration.current) {
            await command("cancel_pairing_code");
            return;
          }
          setNow(Date.now());
          setPairingCode(value);
          setPairingCodeStatus({ active: true, attempts_remaining: 5 });
        });
      });
    codeWork.current = work;
    try {
      await work;
    } finally {
      if (generation === codeGeneration.current) setCodeLoading(false);
    }
  };
  const closeCode = () => {
    codeGeneration.current += 1;
    setCodeOpen(false);
    setCodeLoading(false);
    setPairingCode(null);
    const work = codeWork.current
      .catch(() => {})
      .then(() => command("cancel_pairing_code"));
    codeWork.current = work;
    void work.catch((error) => notify(errorMessage(error), true));
  };
  const capture = async () => {
    const peerDeviceId = selectedId;
    if (!peerDeviceId) return;
    await run("screenshot", async () => {
      const result = await command<ScreenshotPreview | null>(
        "capture_screenshot",
        { peerDeviceId },
      );
      if (result) setScreenshot(result);
    });
  };
  const discardScreenshot = () => {
    const image = screenshot;
    if (!image || busy.has("screenshot-send")) return;
    setScreenshot(null);
    void command("discard_screenshot", { id: image.id }).catch((error) =>
      notify(errorMessage(error), true),
    );
  };
  const sendScreenshot = async () => {
    const image = screenshot;
    if (!image) return;
    await run("screenshot-send", async () => {
      const result = await command<{ peer_device_id: string; path: string }>(
        "commit_screenshot",
        { id: image.id },
      );
      setScreenshot((current) =>
        current?.id === image.id ? { ...current, path: result.path } : current,
      );
      if (await sendPaths(result.peer_device_id, [result.path], false))
        setScreenshot(null);
    });
  };
  const saveSettings = async (
    draft: Settings,
    baseline: Settings,
  ): Promise<SettingsSaveResult | null> => {
    let result: SettingsSaveResult | null = null;
    await run("settings", async () => {
      const current = await command<Snapshot>("get_snapshot");
      const settings = mergeSettingsDraft(current.settings, baseline, draft);
      await command("save_settings", { settings });
      if (settings.autostart !== current.settings.autostart)
        await command("set_autostart", { enabled: settings.autostart });
      const portChanged = settings.listen_port !== current.settings.listen_port;
      result = { settings, portChanged };
      notify(
        portChanged ? "设置已保存，请重启 FileMaster 使端口生效" : "设置已保存",
      );
    });
    return result;
  };
  const openPanel = (value: Panel) => {
    setMenu(false);
    setPanel(value);
  };
  const connectRemote = (target: DeviceView) => {
    const deviceId = target.peer.device_id;
    return run("remote-connect", async () => {
      const peer = await command<PeerView>("reconnect_device", { deviceId });
      if (peer.status === "incompatible")
        throw new Error(peer.error || "请更新双方 FileMaster 后使用远控");
      if (!peer.remote_authorized) {
        showAdd({ ...target, ...peer });
        return;
      }
      await command("connect_remote", { deviceId });
      await remote.refresh();
    });
  };
  const deviceContextMenu = (event: MouseEvent, device: DeviceView) => {
    // Opening a menu never switches the conversation or starts a connection.
    const deviceId = device.peer.device_id;
    const current = () => {
      const value = devicesRef.current.find(
        (item) => item.peer.device_id === deviceId,
      );
      if (!value) throw new Error("这台电脑已不在设备列表中");
      return value;
    };
    const requirePaired = () => {
      const value = current();
      if (
        !desktop || !value.paired ||
        value.status === "pairing_required" || value.status === "incompatible"
      )
        throw new Error("请先验证设备并确认双方版本兼容");
      return value;
    };
    const usable = desktop && device.paired &&
      device.status !== "pairing_required" && device.status !== "incompatible";
    const items: ContextMenuItem[] = [
      {
        id: "chat", label: "打开聊天",
        onSelect: () => selectDevice(current().peer.device_id),
      },
      {
        id: "details", label: "查看设备详情",
        onSelect: () => {
          setSelectedId(current().peer.device_id);
          setDetails(true);
          setMenu(false);
        },
      },
      {
        id: "name", label: "复制设备名称", separatorBefore: true,
        onSelect: () => copy(current().peer.device_name),
      },
      {
        id: "address", label: "复制连接地址",
        onSelect: () => copy(current().peer.address),
      },
      { id: "identity", label: "复制设备身份", onSelect: () => copy(deviceId) },
      {
        id: "reconnect", label: "重新连接", separatorBefore: true,
        disabled: !desktop || busy.has(`reconnect:${deviceId}`),
        onSelect: async () => {
          current();
          await run(`reconnect:${deviceId}`, () =>
            command("reconnect_device", { deviceId }),
          );
        },
      },
      {
        id: "remote", label: "远程控制",
        disabled: !usable || busy.has("remote-connect"),
        onSelect: async () => { await connectRemote(requirePaired()); },
      },
    ];
    if (!device.paired || !device.remote_authorized)
      items.push({
        id: "pair", label: "验证设备",
        disabled: !desktop || device.status === "incompatible" || busy.has("connect"),
        onSelect: () => {
          const value = current();
          if (!desktop || value.status === "incompatible" || busyRef.current.has("connect"))
            throw new Error("当前无法验证设备，请稍后重试");
          showAdd(value);
        },
      });
    if (device.paired)
      items.push({
        id: "unpair", label: "解除配对…", danger: true, separatorBefore: true,
        disabled: !desktop || busy.has("unpair"),
        onSelect: () => {
          const value = current();
          if (value.paired && !busyRef.current.has("unpair")) setConfirmUnpair(value);
        },
      });
    openContextMenu(event, { label: `${device.peer.device_name} 的操作`, items });
  };
  const localContextMenu = (event: MouseEvent) => {
    const settings = snapshot?.settings;
    const addresses = snapshot?.interfaces.map(
      (item) => `${item.address}:${snapshot.settings.listen_port}`,
    ).join("\n") ?? "";
    openContextMenu(event, {
      label: "本机操作",
      items: [
        {
          id: "local-name", label: "复制设备名称", disabled: !settings,
          onSelect: () => copy(settings?.device_name ?? ""),
        },
        {
          id: "local-address", label: "复制连接地址", disabled: !addresses,
          onSelect: () => copy(addresses),
        },
        {
          id: "receive-dir", label: "打开接收文件夹", separatorBefore: true,
          disabled: !desktop || busy.has("open"),
          onSelect: async () => { await run("open", () => command("open_receive_dir")); },
        },
        {
          id: "receive-path", label: "复制接收位置", disabled: !settings?.download_dir,
          onSelect: () => copy(settings?.download_dir ?? ""),
        },
        {
          id: "settings", label: "偏好设置", separatorBefore: true,
          onSelect: () => openPanel("settings"),
        },
        { id: "remote-settings", label: "远程控制设置", onSelect: () => openPanel("remote") },
        { id: "history", label: "传输历史", onSelect: () => openPanel("history") },
        {
          id: "help", label: "使用帮助",
          onSelect: () => { setMenu(false); setHelpSection("start"); },
        },
      ],
    });
  };
  const visibleConversation =
    conversationOwner.current === selectedId
      ? conversation
      : emptyConversation();
  const textError = selectedDraft.trim() ? chatTextError(selectedDraft) : null;
  const currentTaskIds = new Set(snapshot?.tasks.map((task) => task.id) ?? []);
  const taskUpdates = new Map(
    snapshot?.tasks.map((task) => [task.id, task]) ?? [],
  );
  const displayedTasks = visibleConversation.tasks
    .filter(
      (task) =>
        currentTaskIds.has(task.id) ||
        task.sequence > (snapshot?.timeline_sequence ?? 0),
    )
    .map((task) => taskUpdates.get(task.id) ?? task);
  const remaining = pairingCode
    ? Math.max(0, Math.ceil(pairingCode.expires_at - now / 1000))
    : 0;

  const codeActive =
    remaining > 0 && pairingCodeStatus?.active && !pairingStatusError;
  const codeStatusLabel = pairingStatusError
    ? "无法确认验证码状态，请重新生成"
    : pairingCodeStatus?.exhausted
      ? "验证码尝试次数已耗尽，请重新生成"
      : codeActive
        ? `有效期还剩 ${Math.floor(remaining / 60)}:${String(remaining % 60).padStart(2, "0")} · 可尝试 ${pairingCodeStatus?.attempts_remaining ?? 5} 次`
        : "验证码已使用、过期或取消，请重新生成";

  return (
    <div className="messenger-shell">
      <aside className="device-sidebar" aria-label="电脑会话">
        <div className="messenger-brand">
          <span>
            <Files size={21} />
          </span>
          <strong>FileMaster</strong>
          <small>设备直连</small>
        </div>
        <div className="device-search-row">
          <label className="device-search">
            <Search size={16} />
            <input
              aria-label="搜索电脑"
              placeholder="搜索电脑"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
          <IconButton
            title="添加电脑"
            disabled={!desktop}
            onClick={() => showAdd()}
          >
            <Plus size={20} />
          </IconButton>
        </div>
        <div
          className="device-list"
          role="list"
          aria-label="已连接或曾经连接的电脑"
        >
          {visibleDevices(devices, query).map((device) => (
            <button
              key={device.peer.device_id}
              role="listitem"
              className={`device-list-item ${selectedId === device.peer.device_id ? "selected" : ""}`}
              aria-current={
                selectedId === device.peer.device_id ? "true" : undefined
              }
              onClick={() => selectDevice(device.peer.device_id)}
              onContextMenu={(event) => deviceContextMenu(event, device)}
            >
              <span className="device-avatar">
                <Monitor size={23} />
                <i className={device.status === "ready" ? "online" : ""} />
              </span>
              <span className="device-item-content">
                <span className="device-item-title">
                  <strong>{device.peer.device_name}</strong>
                  <time>{shortTime(device.last_activity)}</time>
                </span>
                <span className="device-item-preview">
                  <span>
                    {drafts[device.peer.device_id] ? (
                      <>
                        <em>[草稿]</em> {drafts[device.peer.device_id]}
                      </>
                    ) : (
                      device.last_message || deviceStatus(device)
                    )}
                  </span>
                  {device.unread_count > 0 && (
                    <b aria-label={`${device.unread_count} 条未读`}>
                      {device.unread_count > 99 ? "99+" : device.unread_count}
                    </b>
                  )}
                </span>
              </span>
            </button>
          ))}
          {!devices.length && (
            <div className="device-list-empty">
              <Monitor size={26} strokeWidth={1.4} />
              <p>连接你的第一台电脑</p>
              <span>聊天、传文件、远程协作</span>
              <button
                className="text-button"
                disabled={!desktop}
                onClick={() => showAdd()}
              >
                <Plus size={14} />
                添加电脑
              </button>
            </div>
          )}
          {!!devices.length && !visibleDevices(devices, query).length && (
            <p className="device-no-results">没有找到匹配的电脑</p>
          )}
        </div>
        <div className="local-device-menu" ref={menuRef}>
          {menu && (
            <div
              className="local-popover"
              role="dialog"
              aria-label="本机信息与设置"
            >
              <div className="local-popover-heading">
                <Monitor size={18} />
                <strong>{snapshot?.settings.device_name || "本机"}</strong>
                <span>v{appVersion}{import.meta.env.VITE_FILEMASTER_BUILD && ` · ${import.meta.env.VITE_FILEMASTER_BUILD}`}</span>
              </div>
              <div className="local-network-info">
                <span>
                  <Wifi size={13} />
                  内网 IP
                </span>
                {snapshot?.interfaces.length ? (
                  snapshot.interfaces.map((item, index) => (
                    <div key={`${item.name}-${item.address}-${index}`}>
                      <code>{item.address}</code>
                      <IconButton
                        title={`复制 ${item.address}`}
                        onClick={() => void copy(item.address)}
                      >
                        <Copy size={13} />
                      </IconButton>
                    </div>
                  ))
                ) : (
                  <small>{desktop ? "未检测到内网地址" : "在桌面端显示"}</small>
                )}
              </div>
              <button
                className="local-receive-location"
                disabled={!desktop}
                onClick={() =>
                  void run("open", () => command("open_receive_dir"))
                }
              >
                <FolderOpen size={15} />
                <span>
                  <small>接收位置</small>
                  <span title={snapshot?.settings.download_dir}>
                    {snapshot?.settings.download_dir || "下载 / FileMaster"}
                  </span>
                </span>
              </button>
              <div className="local-menu-divider" />
              <button disabled={!desktop} onClick={() => void generateCode()}>
                <Link2 size={16} />
                连接新电脑<span className="menu-hint">生成验证码</span>
              </button>
              <button onClick={() => openPanel("settings")}>
                <Settings2 size={16} />
                偏好设置
              </button>
              <button onClick={() => openPanel("remote")}>
                <Monitor size={16} />
                远程控制设置
              </button>
              <button onClick={() => openPanel("history")}>
                <History size={16} />
                传输历史
              </button>
              <button
                onClick={() => {
                  setMenu(false);
                  setHelpSection("start");
                }}
              >
                <HelpCircle size={16} />
                使用帮助
              </button>
              {snapshot?.public_ip && (
                <small className="local-public-ip">
                  公网出口 {snapshot.public_ip}
                </small>
              )}
            </div>
          )}
          <button
            className={`local-device-trigger ${menu ? "opened" : ""}`}
            onClick={() => setMenu(!menu)}
            onContextMenu={localContextMenu}
            aria-expanded={menu}
            aria-haspopup="dialog"
          >
            <span className="local-avatar">
              <Monitor size={20} />
            </span>
            <strong>{snapshot?.settings.device_name || "本机"}</strong>
            <ChevronUp size={15} />
          </button>
        </div>
      </aside>
      <div className="conversation-workspace">
        {!desktop && (
          <div className="messenger-banner">
            <Monitor size={15} />
            网页预览 · 连接、聊天和传输请使用桌面端
          </div>
        )}
        {(bridgeError || snapshot?.server_error) && (
          <div className="messenger-banner error" role="alert">
            <CircleAlert size={15} />
            <span>{bridgeError || snapshot?.server_error}</span>
            <button onClick={() => void refresh()}>重试</button>
          </div>
        )}
        <RemoteSessionBanner
          status={remote.status}
          statusError={remote.error}
          refresh={remote.refresh}
        />
        {!snapshot ? (
          <div className="messenger-welcome">
            <LoaderCircle className="spin" size={24} />
            <p>正在连接本机服务…</p>
          </div>
        ) : selected ? (
          <div className="conversation-columns">
            <section
              className="conversation-main"
              ref={chatRef}
              aria-label={`与 ${selected.peer.device_name} 的聊天`}
              onDragOver={(event) => event.preventDefault()}
              onDrop={(event) => event.preventDefault()}
            >
              <header className="conversation-header">
                <button
                  className="conversation-device-badge"
                  onClick={() => setDetails(!details)}
                  onContextMenu={(event) => deviceContextMenu(event, selected)}
                  aria-expanded={details}
                  aria-controls="device-inspector"
                >
                  <Monitor size={17} />
                  <strong>{selected.peer.device_name}</strong>
                  <ChevronDown
                    size={14}
                    className={details ? "rotate-up" : ""}
                  />
                </button>
                <span
                  className={`conversation-presence ${selected.status === "ready" ? "online" : ""}`}
                >
                  <i />
                  {deviceStatus(selected)}
                </span>
              </header>
              {(!selected.paired ||
                selected.status === "pairing_required" ||
                selected.status === "incompatible") && (
                <div className="conversation-notice">
                  <ShieldCheck size={16} />
                  <span>
                    {selected.status === "incompatible"
                      ? "请将双方 FileMaster 升级到 0.5.0 或更新版本"
                      : "验证这台电脑后，即可聊天、发送文件和远程控制"}
                  </span>
                  {selected.status !== "incompatible" && (
                    <button onClick={() => showAdd(selected)}>验证设备</button>
                  )}
                </div>
              )}
              {conversationError && (
                <div className="conversation-notice error" role="alert">
                  <CircleAlert size={15} />
                  <span>{conversationError}</span>
                  <button
                    onClick={() =>
                      selectedId && void loadConversation(selectedId)
                    }
                  >
                    重试
                  </button>
                </div>
              )}
              <ChatTimeline
                deviceId={selected.peer.device_id}
                messages={visibleConversation.messages}
                tasks={displayedTasks}
                busy={busy}
                loading={loadingConversation || loadingEarlier}
                hasEarlier={!!visibleConversation.next_cursor}
                onEarlier={() => void earlier()}
                onControl={(task, action) =>
                  void run(task.id, () =>
                    command("control_transfer", { id: task.id, action }),
                  )
                }
                onCancel={setConfirmCancel}
                onRetryText={(message) => void sendText(message)}
                onError={(message) => notify(message, true)}
              />
              <div className="chat-composer">
                {textError && (
                  <p className="chat-inline-error" role="alert">
                    {textError}
                  </p>
                )}
                {!!failedFiles[selected.peer.device_id]?.length && (
                  <div className="composer-failures" aria-label="未发送的文件">
                    {failedFiles[selected.peer.device_id].map((failure) => (
                      <div key={failure.id}>
                        <CircleAlert size={14} />
                        <span>
                          <strong>
                            {failure.paths
                              .map((path) => path.split(/[\\/]/).pop())
                              .join("、")}
                          </strong>
                          <small>{failure.error}</small>
                        </span>
                        <button
                          disabled={!canUseConversation}
                          onClick={() => {
                            const deviceId = selected.peer.device_id;
                            setFailedFiles((current) => ({
                              ...current,
                              [deviceId]: current[deviceId].filter(
                                (item) => item.id !== failure.id,
                              ),
                            }));
                            void sendPaths(deviceId, failure.paths);
                          }}
                        >
                          重试
                        </button>
                        <IconButton
                          title="移除未发送文件提示"
                          onClick={() =>
                            setFailedFiles((current) => ({
                              ...current,
                              [selected.peer.device_id]: current[
                                selected.peer.device_id
                              ].filter((item) => item.id !== failure.id),
                            }))
                          }
                        >
                          <X size={12} />
                        </IconButton>
                      </div>
                    ))}
                  </div>
                )}
                {(preparing[selected.peer.device_id] ?? 0) > 0 && (
                  <div className="composer-preparing" role="status">
                    <LoaderCircle size={13} className="spin" />
                    正在检查文件，完成后直接传输…
                  </div>
                )}
                <textarea
                  key={selected.peer.device_id}
                  ref={inputRef}
                  aria-label="输入消息"
                  placeholder={
                    canUseConversation
                      ? "输入消息，或将文件拖到这里"
                      : selected.status === "incompatible"
                        ? "升级后即可发送消息"
                        : "验证设备后即可发送消息"
                  }
                  value={selectedDraft}
                  onChange={(event) =>
                    changeDraft(selected.peer.device_id, event.target.value)
                  }
                  disabled={!desktop}
                  onBlur={() => {
                    const deviceId = selected.peer.device_id;
                    window.clearTimeout(draftTimers.current.get(deviceId));
                    draftTimers.current.delete(deviceId);
                    saveDraft(
                      deviceId,
                      draftsRef.current[deviceId] ?? selected.draft,
                    );
                  }}
                />
                <div className="composer-toolbar">
                  <div className="composer-tools">
                    <IconButton
                      title="发送文件（选择后直接发送）"
                      disabled={!canUseConversation || busy.has("pick")}
                      onClick={() => void pick(false)}
                    >
                      <FileUp size={20} />
                    </IconButton>
                    <IconButton
                      title="发送文件夹（选择后直接发送）"
                      disabled={!canUseConversation || busy.has("pick")}
                      onClick={() => void pick(true)}
                    >
                      <Folder size={20} />
                    </IconButton>
                    <IconButton
                      title="截图并发送"
                      disabled={!canUseConversation || busy.has("screenshot")}
                      onClick={() => void capture()}
                    >
                      {busy.has("screenshot") ? (
                        <LoaderCircle size={20} className="spin" />
                      ) : (
                        <ScanLine size={20} />
                      )}
                    </IconButton>
                    <span className="composer-separator" />
                    <IconButton
                      title="远程控制这台电脑"
                      disabled={
                        !canUseConversation || busy.has("remote-connect")
                      }
                      onClick={() => void connectRemote(selected)}
                    >
                      {busy.has("remote-connect") ? (
                        <LoaderCircle size={20} className="spin" />
                      ) : (
                        <Monitor size={20} />
                      )}
                    </IconButton>
                  </div>
                  <span className="composer-hint">Enter 换行</span>
                  <button
                    className="chat-send-button"
                    disabled={
                      !canUseConversation ||
                      !!chatTextError(selectedDraft) ||
                      busy.has(`compose:${selected.peer.device_id}`)
                    }
                    onClick={() => void sendText()}
                  >
                    {busy.has(`compose:${selected.peer.device_id}`) ? (
                      <LoaderCircle size={15} className="spin" />
                    ) : (
                      <Send size={15} />
                    )}
                    发送
                  </button>
                </div>
              </div>
              {dragging && (
                <div className="conversation-drop-overlay">
                  <div>
                    <FileUp size={33} />
                    <strong>松开，发送给 {selected.peer.device_name}</strong>
                    <span>检查完成后直接开始传输</span>
                  </div>
                </div>
              )}
            </section>
            {details && (
              <aside
                className="device-inspector"
                id="device-inspector"
                aria-label="设备详情"
                tabIndex={0}
                onContextMenu={(event) => deviceContextMenu(event, selected)}
              >
                <header>
                  <h2>设备详情</h2>
                  <IconButton
                    title="关闭设备详情"
                    onClick={() => setDetails(false)}
                  >
                    <X size={18} />
                  </IconButton>
                </header>
                <div className="inspector-identity">
                  <span>
                    <Monitor size={36} strokeWidth={1.4} />
                  </span>
                  <h3>{selected.peer.device_name}</h3>
                  <p>{deviceStatus(selected)}</p>
                </div>
                <dl>
                  <dt>连接地址</dt>
                  <dd>
                    <code>{selected.peer.address}</code>
                    <IconButton
                      title="复制设备地址"
                      onClick={() => void copy(selected.peer.address)}
                    >
                      <Copy size={13} />
                    </IconButton>
                  </dd>
                  <dt>FileMaster 版本</dt>
                  <dd>{selected.app_version || "连接后获取"}</dd>
                  <dt>设备授权</dt>
                  <dd>{selected.paired ? "已授权" : "未授权"}</dd>
                  <dt>远控验证</dt>
                  <dd>
                    {selected.remote_authorized ? "已验证" : "远控前需验证设备"}
                  </dd>
                  <dt>最近连接</dt>
                  <dd>
                    {selected.last_seen
                      ? new Date(selected.last_seen * 1000).toLocaleString(
                          "zh-CN",
                        )
                      : "尚未连接"}
                  </dd>
                  <dt>设备身份</dt>
                  <dd
                    className="device-fingerprint"
                    title={selected.peer.device_id}
                  >
                    {selected.peer.device_id}
                  </dd>
                </dl>
                {selected.error && (
                  <p className="chat-inline-error">{selected.error}</p>
                )}
                <button
                  className="button secondary inspector-reconnect"
                  disabled={!desktop || busy.has("reconnect")}
                  onClick={() =>
                    void run("reconnect", async () => {
                      await command("reconnect_device", {
                        deviceId: selected.peer.device_id,
                      });
                    })
                  }
                >
                  <RefreshCw size={15} />
                  重新连接
                </button>
                {selected.paired && (
                  <button
                    className="inspector-unpair"
                    onClick={() => setConfirmUnpair(selected)}
                  >
                    <Unplug size={15} />
                    解除配对
                  </button>
                )}
              </aside>
            )}
          </div>
        ) : (
          <main className="messenger-welcome">
            <span className="welcome-symbol">
              <MessageSquare size={37} strokeWidth={1.3} />
            </span>
            <h1>从一台电脑开始</h1>
            <p>在左侧选择电脑，或连接一台新设备</p>
            <button
              className="button primary"
              disabled={!desktop}
              onClick={() => showAdd()}
            >
              <Plus size={16} />
              添加电脑
            </button>
            <span className="welcome-note">
              <ShieldCheck size={13} />
              文件与消息在设备间直接传输
            </span>
          </main>
        )}
      </div>
      <ReceiveNotifications
        inbox={receiveInbox}
        busy={busy}
        onDismiss={(id) => dispatchReceive({ type: "dismissed", id })}
        onClear={() => dispatchReceive({ type: "cleared" })}
        onOpen={(completion) =>
          void run(`receive-open-${completion.id}`, () =>
            command("open_receive_dir", { path: completion.target_dir }),
          )
        }
        onHistory={() => {
          openPanel("history");
          dispatchReceive({ type: "cleared" });
        }}
      />
      {toast && (
        <div
          className={`toast ${toast.error ? "toast-error" : ""}`}
          role={toast.error ? "alert" : "status"}
        >
          {toast.error ? <CircleAlert size={18} /> : <Check size={18} />}
          <span>{toast.message}</span>
          <button aria-label="关闭提示" onClick={() => setToast(null)}>
            <X size={15} />
          </button>
        </div>
      )}
      {addOpen && (
        <Modal
          title={pendingPeer ? "验证电脑" : "添加电脑"}
          onClose={() => {
            if (!busy.has("connect")) {
              setAddOpen(false);
              setCode("");
            }
          }}
        >
          <form
            className="connection-dialog"
            onSubmit={(event) => void connect(event)}
          >
            <p>
              {pendingPeer
                ? `在「${pendingPeer.peer.device_name}」左下角菜单打开“连接新电脑”，将六位验证码填入下方。`
                : "输入对方的内网 IP。首次连接需要对方电脑生成的六位验证码。"}
            </p>
            <label className="form-field">
              <span>对方 IP 地址与端口</span>
              <input
                autoFocus={!pendingPeer}
                value={address}
                onChange={(event) => {
                  setAddress(event.target.value);
                  setPendingPeer(null);
                  setCode("");
                }}
                placeholder="192.0.2.12:39871"
                maxLength={64}
                autoComplete="off"
                spellCheck={false}
                disabled={busy.has("connect")}
              />
            </label>
            {pendingPeer && (
              <label className="form-field">
                <span>六位验证码</span>
                <input
                  className="pairing-code-input"
                  autoFocus
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  value={code}
                  onChange={(event) =>
                    setCode(event.target.value.replace(/\D/g, "").slice(0, 6))
                  }
                  placeholder="000000"
                  maxLength={6}
                  disabled={busy.has("connect")}
                />
              </label>
            )}
            {connectError && (
              <p className="chat-inline-error" role="alert">
                {connectError}
              </p>
            )}
            <div className="modal-actions">
              <button
                type="button"
                className="button secondary"
                disabled={busy.has("connect")}
                onClick={() => setAddOpen(false)}
              >
                取消
              </button>
              <button
                className="button primary"
                disabled={
                  busy.has("connect") ||
                  !address.trim() ||
                  (!!pendingPeer && code.length !== 6)
                }
              >
                {busy.has("connect") ? (
                  <LoaderCircle className="spin" size={15} />
                ) : (
                  <Link2 size={15} />
                )}
                {busy.has("connect")
                  ? "正在连接…"
                  : pendingPeer
                    ? "验证并连接"
                    : "连接"}
              </button>
            </div>
          </form>
        </Modal>
      )}
      {codeOpen && (
        <Modal title="连接新电脑" onClose={closeCode}>
          <div className="pairing-code-dialog">
            <p>在另一台电脑输入本机地址和验证码，即可完成双向配对。</p>
            <div className="pairing-addresses">
              {snapshot?.interfaces.map((item) => (
                <button
                  key={`${item.name}-${item.address}`}
                  onClick={() =>
                    void copy(
                      `${item.address}:${snapshot.settings.listen_port}`,
                    )
                  }
                >
                  <Wifi size={14} />
                  <code>
                    {item.address}:{snapshot.settings.listen_port}
                  </code>
                  <Copy size={13} />
                </button>
              ))}
            </div>
            {codeLoading ? (
              <div className="pairing-code-display">
                <LoaderCircle size={25} className="spin" />
              </div>
            ) : (
              <>
                <div
                  className={`pairing-code-display ${codeActive ? "" : "expired"}`}
                  aria-label="本机验证码"
                >
                  {codeActive ? pairingCode?.code : "------"}
                </div>
                <p className="pairing-expiry">{codeStatusLabel}</p>
              </>
            )}
            <div className="modal-actions">
              <button
                className="button secondary"
                disabled={codeLoading}
                onClick={() => void generateCode()}
              >
                <RefreshCw size={15} />
                重新生成
              </button>
              <button className="button primary" onClick={closeCode}>
                完成
              </button>
            </div>
          </div>
        </Modal>
      )}
      {screenshot && (
        <Modal
          title="发送截图"
          className="screenshot-preview-dialog"
          onClose={discardScreenshot}
        >
          <p className="modal-description">
            发送给{" "}
            {devices.find(
              (device) => device.peer.device_id === screenshot.peer_device_id,
            )?.peer.device_name || "所选电脑"}
          </p>
          <img src={convertFileSrc(screenshot.path)} alt="待发送的截图" />
          <div className="modal-actions">
            <button
              className="button secondary"
              disabled={busy.has("screenshot-send")}
              onClick={discardScreenshot}
            >
              取消
            </button>
            <button
              className="button primary"
              disabled={busy.has("screenshot-send")}
              onClick={() => void sendScreenshot()}
            >
              {busy.has("screenshot-send") ? (
                <LoaderCircle size={15} className="spin" />
              ) : (
                <Send size={15} />
              )}
              发送截图
            </button>
          </div>
        </Modal>
      )}
      {panel && snapshot && (
        <Modal
          title={
            panel === "settings"
              ? "偏好设置"
              : panel === "remote"
                ? "远程控制"
                : "传输历史"
          }
          className="workspace-dialog"
          onClose={() => setPanel(null)}
        >
          {panel === "settings" ? (
            <SettingsPage
              initial={snapshot.settings}
              disabled={!desktop}
              busy={busy.has("settings")}
              onSave={saveSettings}
              onPick={async () => {
                try {
                  const path = await open({
                    directory: true,
                    multiple: false,
                    title: "选择接收文件的保存位置",
                  });
                  return typeof path === "string" ? path : null;
                } catch (error) {
                  notify(errorMessage(error), true);
                  return null;
                }
              }}
            />
          ) : panel === "remote" ? (
            <RemotePage
              status={remote.status}
              statusError={remote.error}
              refresh={remote.refresh}
            />
          ) : (
            <HistoryPage
              tasks={snapshot.tasks}
              busy={busy}
              disabled={!desktop}
              onRetry={(task) =>
                run(
                  task.id,
                  () =>
                    command("control_transfer", {
                      id: task.id,
                      action: "resume",
                    }),
                  "已请求继续传输",
                )
              }
              onClear={async (ids) => {
                const count = await command<number>("clear_history", { ids });
                await refresh();
                return count;
              }}
              onOpen={(path) =>
                void run("open", () => command("open_receive_dir", { path }))
              }
            />
          )}
        </Modal>
      )}
      {confirmCancel && (
        <Modal title="取消这次传输？" onClose={() => setConfirmCancel(null)}>
          <p className="modal-description">
            未完成的临时文件将被清理，已完成的文件会保留。若希望稍后继续，请选择暂停。
          </p>
          <div className="modal-actions">
            <button
              className="button secondary"
              onClick={() => setConfirmCancel(null)}
            >
              保留任务
            </button>
            <button
              className="button danger"
              disabled={busy.has(confirmCancel.id)}
              onClick={async () => {
                if (
                  await run(confirmCancel.id, () =>
                    command("control_transfer", {
                      id: confirmCancel.id,
                      action: "cancel",
                    }),
                  )
                )
                  setConfirmCancel(null);
              }}
            >
              取消传输
            </button>
          </div>
        </Modal>
      )}
      {confirmUnpair && (
        <Modal
          title={`解除与 ${confirmUnpair.peer.device_name} 的配对？`}
          onClose={() => setConfirmUnpair(null)}
        >
          <p className="modal-description">
            这台电脑的通信和远控将停止。聊天记录及已收文件会保留，重新通信需要再次验证。
          </p>
          <div className="modal-actions">
            <button
              className="button secondary"
              onClick={() => setConfirmUnpair(null)}
            >
              保留配对
            </button>
            <button
              className="button danger"
              disabled={busy.has("unpair")}
              onClick={async () => {
                if (
                  await run("unpair", async () => {
                    await command("unpair_device", {
                      deviceId: confirmUnpair.peer.device_id,
                    });
                    await remote.refresh();
                  })
                )
                  setConfirmUnpair(null);
              }}
            >
              解除配对
            </button>
          </div>
        </Modal>
      )}
      {helpSection && (
        <HelpGuide
          initialSection={
            helpSection === "troubleshooting" ? "troubleshooting" : undefined
          }
          onClose={() => setHelpSection(null)}
        />
      )}
    </div>
  );
}

export default App;
