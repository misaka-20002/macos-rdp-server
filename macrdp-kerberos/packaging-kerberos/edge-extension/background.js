// Passes websites' passkey requests to macOS RDP Server while a Windows client
// that can answer them is connected. At other times this extension is detached,
// and Edge uses the Mac's own passkeys. See src/webauthn.rs for the other end.
const HOST = "local.macos_rdp_server.webauthn";
const proxy = chrome.webAuthenticationProxy;

let port = null;
let attached = false;
let changes = Promise.resolve(); // attach and detach run one after another
const pending = new Map(); // requestId -> function that completes it

function setAttached(want) {
  changes = changes.then(async () => {
    if (want === attached) return;
    const error = want ? await proxy.attach() : await proxy.detach();
    if (error) console.error(want ? "attach:" : "detach:", error);
    else attached = want;
  }).catch((e) => console.error(e));
}

function failAll() {
  for (const complete of pending.values()) {
    complete({ error: { name: "NotAllowedError", message: "The remote session ended." } });
  }
  pending.clear();
}

function connect() {
  if (port) return;
  const p = (port = chrome.runtime.connectNative(HOST));
  p.onMessage.addListener((m) => {
    if (m.type === "state") {
      if (!m.active) failAll();
      setAttached(m.active);
    } else if (m.type === "result") {
      const complete = pending.get(m.id);
      pending.delete(m.id);
      complete?.(m);
    }
  });
  p.onDisconnect.addListener(() => {
    console.warn("app not reachable:", chrome.runtime.lastError?.message);
    port = null;
    failAll();
    setAttached(false);
  });
}

function ask(type, requestId, options, complete) {
  pending.set(requestId, (m) =>
    Promise.resolve(complete(m)).catch((e) => console.error(type, e)));
  connect();
  try {
    port.postMessage({ type, id: requestId, options });
  } catch (e) {
    pending.delete(requestId);
    complete({ error: { name: "NotAllowedError", message: String(e) } });
  }
}

const credential = (finish, requestId) => (m) =>
  finish(m.error
    ? { requestId, error: m.error }
    : { requestId, responseJson: JSON.stringify(m.result) });

proxy.onCreateRequest.addListener((r) =>
  ask("create", r.requestId, JSON.parse(r.requestDetailsJson),
    credential((d) => proxy.completeCreateRequest(d), r.requestId)));
proxy.onGetRequest.addListener((r) =>
  ask("get", r.requestId, JSON.parse(r.requestDetailsJson),
    credential((d) => proxy.completeGetRequest(d), r.requestId)));
proxy.onIsUvpaaRequest.addListener((r) =>
  ask("uvpaa", r.requestId, null, (m) =>
    proxy.completeIsUvpaaRequest({ requestId: r.requestId, isUvpaa: m.result === true })));
proxy.onRequestCanceled.addListener((requestId) => {
  pending.delete(requestId);
  port?.postMessage({ type: "cancel", id: requestId });
});

// Starts this worker with the browser, and again if the app was away.
chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);
chrome.alarms.onAlarm.addListener(connect);
chrome.alarms.create("connect", { periodInMinutes: 0.5 });
connect();
