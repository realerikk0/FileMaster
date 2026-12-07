import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ContextMenuProvider } from "./ContextMenu";
import { ScreenshotOverlay } from "./ScreenshotOverlay";
import { RemoteViewer } from "./RemoteViewer";
import { RemoteActivityWindow } from "./RemoteActivity";
import "./styles.css";
import "./remote.css";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <ContextMenuProvider>
      {new URLSearchParams(window.location.search).has("screenshot") ? (
        <ScreenshotOverlay />
      ) : new URLSearchParams(window.location.search).has("remoteActivity") ? (
        <RemoteActivityWindow />
      ) : new URLSearchParams(window.location.search).has("remote") ? (
        <RemoteViewer
          id={new URLSearchParams(window.location.search).get("remote") || ""}
        />
      ) : (
        <App />
      )}
    </ContextMenuProvider>
  </React.StrictMode>,
);
