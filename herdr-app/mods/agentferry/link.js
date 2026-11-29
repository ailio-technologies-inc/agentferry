// Cmd-click (Ctrl-click) on a Claude or OpenAI sign-in link in a terminal. In a terminal on a machine that follows a
// source, the page opens in the source's browser (`agentferry login --url <url> --no-wait` there: its localhost
// callback is forwarded back, a code to paste is typed in by the person). Anywhere else, Herdr opens it as usual.

import { exec as execArgv, notify } from "herdr";
import { isSignInUrl } from "./core/signin.js";

async function run(machine, args) {
  const on = machine || null;
  try {
    return await execArgv("agentferry", args, { on, timeout: 30_000 });
  } catch {
    return await execArgv("sh", ["-c", 'exec "$HOME/.local/bin/agentferry" "$@"', "agentferry", ...args], { on, timeout: 30_000 });
  }
}

export async function handleLink(click) {
  const url = click?.link?.kind === "url" ? click.link.url : null;
  if (!url || !isSignInUrl(url)) return "pass";
  const machine = click.source?.machine ?? null;
  let status = null;
  try {
    const r = await run(machine, ["status", "--json"]);
    if (r.code === 0) status = JSON.parse(r.stdout);
  } catch {
    return "pass";
  }
  // Not a follower there (or no agentferry): the link opens where Herdr would open it.
  if (!status?.host) return "pass";
  const r = await run(machine, ["login", "--url", url, "--no-wait"]);
  if (r.code !== 0) {
    notify({ title: "agentferry could not send the sign-in page", body: (r.stderr || r.stdout).trim().split("\n").pop(), level: "error" });
    return "pass";
  }
  notify({
    title: `Sign-in page sent to ${status.host.label}`,
    body: "Approve it in the browser there. If the page shows a code, paste it into this terminal.",
    level: "info",
    timeout: 8000,
  });
  return "handled";
}
