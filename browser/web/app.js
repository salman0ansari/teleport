"use strict";

const $ = (id) => document.getElementById(id);
const message = (text) => { $("status").textContent = text; };

function parseLink() {
  const fragment = location.hash.slice(1);
  history.replaceState(null, "", "/");
  const match = /^v1\.([A-Za-z0-9_-]{43})\.([0-9a-f]{64})\.([0-9]{1,8})\.([A-Za-z0-9_-]{1,340})$/.exec(fragment);
  if (!match || Number(match[3]) > 64 * 1024 * 1024) return null;
  const raw = atob(match[4].replaceAll("-", "+").replaceAll("_", "/"));
  const name = new TextDecoder("utf-8", { fatal: true }).decode(
    Uint8Array.from(raw, (c) => c.charCodeAt(0))
  );
  if (!name || name === "." || name === ".." || /[\x00-\x1f\x7f\\/:\u202a-\u202e\u2066-\u2069]/u.test(name)) return null;
  return { token: match[1], digest: match[2], size: Number(match[3]), name };
}

async function receive(link) {
  $("receive").hidden = true;
  $("heading").textContent = "Receiving file";
  message("Keep this tab open while Teleport checks the file.");
  try {
    const response = await fetch("/receive", {
      method: "POST",
      credentials: "omit",
      headers: { Authorization: "Bearer " + link.token },
      cache: "no-store",
      mode: "same-origin",
      redirect: "error",
      referrerPolicy: "no-referrer",
    });
    if (!response.ok || response.headers.get("Content-Type") !== "application/octet-stream") throw new Error();
    const bytes = await response.arrayBuffer();
    const hashed = await crypto.subtle.digest("SHA-256", bytes);
    const digest = Array.from(new Uint8Array(hashed), (n) => n.toString(16).padStart(2, "0")).join("");
    if (bytes.byteLength !== link.size || digest !== link.digest) {
      $("heading").textContent = "Verification failed";
      message("The file did not match the private link. Nothing was saved.");
      return;
    }
    const objectUrl = URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" }));
    const save = $("save");
    save.href = objectUrl;
    save.download = link.name;
    save.hidden = false;
    $("heading").textContent = "File verified";
    message("The SHA-256 checksum matches. Save the file before closing this tab.");
    save.focus();
    addEventListener("pagehide", () => URL.revokeObjectURL(objectUrl), { once: true });
  } catch {
    $("heading").textContent = "Transfer unavailable";
    message("The link may have expired or been used. Ask the sender for a new link.");
  }
}

function init() {
  let link;
  try { link = parseLink(); } catch { link = null; }
  if (!link) return;
  if (location.protocol !== "https:" || !window.isSecureContext || !crypto.subtle) {
    message("A trusted HTTPS connection and Web Crypto are required.");
    return;
  }
  $("name").textContent = link.name;
  $("size").textContent = new Intl.NumberFormat().format(link.size) + " bytes";
  $("item").hidden = false;
  message("This link works once. Keep the sender online until verification finishes.");
  $("receive").hidden = false;
  $("receive").addEventListener("click", () => receive(link), { once: true });
}
init();
