// Sign-in: spotting an agent stopped on a sign-in error, and which links are sign-in pages.
// Mirrors looks_like_auth_error and SIGN_IN_HOSTS in src/remote_auth.rs.

const AUTH_ERRORS = [
  "authentication_error",
  "oauth token has expired",
  "invalid api key",
  "please run /login",
  "run /login",
  "not logged in",
  "401 unauthorized",
  "api error: 401",
  "status 401",
  "token expired or incorrect",
  "sign in again",
  "your access token could not be refreshed",
];

// CSI and OSC sequences, and other ESC-prefixed pairs.
const ANSI = /\u001b\[[0-?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001b[@-Z\\-_]/g;
export const stripAnsi = (s) => String(s ?? "").replace(ANSI, "");

/** Whether what a coding agent's terminal shows looks like it is stopped on its sign-in. */
export function looksLikeAuthError(text) {
  const t = stripAnsi(text).toLowerCase();
  return AUTH_ERRORS.some((p) => t.includes(p));
}

export const SIGN_IN_HOSTS = ["claude.ai", "claude.com", "platform.claude.com", "console.anthropic.com", "auth.openai.com"];

// The pages that start a sign-in (the herdr TUI plugin's link pattern): a Claude or OpenAI OAuth page.
export const SIGN_IN_PATTERN =
  "^https://(claude\\.ai/oauth/|claude\\.com/cai/oauth/|platform\\.claude\\.com/oauth/|console\\.anthropic\\.com/oauth/|auth\\.openai\\.com/)";

/** Whether a URL is a sign-in page agentferry will open on the source (https, a known sign-in site, an OAuth path). */
export function isSignInUrl(url) {
  return new RegExp(SIGN_IN_PATTERN).test(String(url ?? ""));
}

/** claude or codex, from a sign-in page's host. */
export function harnessOfUrl(url) {
  return /^https:\/\/auth\.openai\.com\//.test(String(url ?? "")) ? "codex" : "claude";
}

/** Whether an agent status change should make us look at its screen: it stopped (blocked, idle or done) after working,
 *  or it is newly blocked. */
export function stoppedNow(prev, next) {
  if (!next || next === prev) return false;
  if (next === "blocked") return true;
  return prev === "working" && (next === "idle" || next === "done");
}
