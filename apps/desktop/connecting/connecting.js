// The packaged app's only bundled page. The window shows the daemon's own origin, so the web UI
// and the login cookie are same-origin and the UI can't drift out of version with the daemon;
// this page just waits for the daemon and then navigates there. Keep the address in step with
// DIRECTOR_ADDR's default and tauri.conf.json's CSP.
const DAEMON = "http://127.0.0.1:7777";
const POLL_MS = 1000;
const HINT_AFTER_MS = 5000;

document.getElementById("address").textContent = DAEMON;
const started = Date.now();

async function daemonIsUp() {
  try {
    // no-cors: the answer is opaque, but any HTTP response means something is listening, and
    // a refused connection rejects. /api/health needs no login.
    await fetch(`${DAEMON}/api/health`, {
      mode: "no-cors",
      cache: "no-store",
      signal: AbortSignal.timeout(3000),
    });
    return true;
  } catch {
    return false;
  }
}

while (!(await daemonIsUp())) {
  if (Date.now() - started > HINT_AFTER_MS) {
    document.getElementById("hint").hidden = false;
  }
  await new Promise((resolve) => setTimeout(resolve, POLL_MS));
}
location.replace(`${DAEMON}/`);
