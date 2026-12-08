import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";

window.__QHTD_DESKTOP__ = true;

async function invokeJson(cmd, args) {
  const { invoke } = window.__TAURI__.core;
  return await invoke(cmd, args);
}

window.qhtdBridge = {
  loginAppleID: (email, password, twoFaCode) =>
    invokeJson("login_apple_id", {
      email,
      password,
      twoFaCode: twoFaCode || "",
    }),
  lookupApp: (query) => invokeJson("lookup_app", { appQuery: query }),
  downloadIPA: (appId, versionId) =>
    invokeJson("download_ipa", { appId, versionId }),
};

window.dispatchEvent(new Event("qhtdBridgeReady"));

ReactDOM.createRoot(document.getElementById("root")).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
