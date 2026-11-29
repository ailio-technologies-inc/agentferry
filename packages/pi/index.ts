import { execFile } from "node:child_process";
import type {
	ExtensionAPI,
	ExtensionCommandContext,
	ExtensionContext,
} from "@earendil-works/pi-coding-agent";

const COMMAND_TIMEOUT_MS = 30_000;
const REFRESH_TIMEOUT_MS = 150_000;
const SESSION_HOOK_TIMEOUT_MS = 6_000;
const MAX_OUTPUT_BYTES = 1024 * 1024;
const COMMANDS = [
	"status",
	"refresh",
	"pair",
	"follow",
	"login",
	"login-code",
	"remote-auth",
	"account",
	"unpair",
	"host",
] as const;

const USAGE =
	"Usage: /agentferry [status | refresh [--force] | pair | follow <ticket> | login [claude|codex] | login-code <code> | remote-auth allow|deny <follower> | account list|remove | unpair <peer> | host <harness>…]";

type NoticeLevel = "info" | "warning" | "error";

export interface CommandResult {
	code: number;
	stdout: string;
	stderr: string;
	errorCode?: string;
	timedOut?: boolean;
	aborted?: boolean;
}

export interface RunOptions {
	timeoutMs: number;
	signal?: AbortSignal;
}

export type Runner = (args: string[], options: RunOptions) => Promise<CommandResult>;

/** Split command arguments without invoking a shell or expanding its metacharacters. */
export function parseArguments(input: string): string[] {
	const args: string[] = [];
	let token = "";
	let quote: "'" | '"' | undefined;
	let escaped = false;
	let started = false;

	for (const char of input) {
		if (escaped) {
			token += char;
			escaped = false;
			started = true;
		} else if (char === "\\" && quote !== "'") {
			escaped = true;
			started = true;
		} else if (quote) {
			if (char === quote) quote = undefined;
			else token += char;
			started = true;
		} else if (char === "'" || char === '"') {
			quote = char;
			started = true;
		} else if (/\s/.test(char)) {
			if (started) args.push(token);
			token = "";
			started = false;
		} else {
			token += char;
			started = true;
		}
	}

	if (escaped) throw new Error("unfinished escape");
	if (quote) throw new Error("unclosed quote");
	if (started) args.push(token);
	return args;
}

export const runAgentFerry: Runner = (args, options) => {
	const binary = process.env.AGENTFERRY_BIN?.trim() || "agentferry";
	return new Promise((resolve) => {
		execFile(
			binary,
			args,
			{
				timeout: options.timeoutMs,
				signal: options.signal,
				maxBuffer: MAX_OUTPUT_BYTES,
				windowsHide: true,
			},
			(error, stdout, stderr) => {
				let code = 0;
				if (error) code = typeof error.code === "number" ? error.code : 1;
				const aborted = options.signal?.aborted ?? false;
				resolve({
					code,
					stdout,
					stderr,
					errorCode: typeof error?.code === "string" ? error.code : undefined,
					timedOut: Boolean(error?.killed && !aborted),
					aborted,
				});
			},
		);
	});
};

function output(result: CommandResult): string {
	return [result.stdout.trim(), result.stderr.trim()].filter(Boolean).join("\n");
}

function present(ctx: ExtensionContext, text: string, level: NoticeLevel): void {
	if (ctx.hasUI) {
		ctx.ui.notify(text, level);
		return;
	}
	// Keep machine-readable stdout intact outside interactive and print modes.
	const stream = ctx.mode === "print" ? process.stdout : process.stderr;
	stream.write(`${text}\n`);
}

function presentResult(ctx: ExtensionCommandContext, result: CommandResult): void {
	if (result.code === 0) {
		present(ctx, output(result) || "agentferry: done.", "info");
		return;
	}
	if (result.errorCode === "ENOENT") {
		present(
			ctx,
			"agentferry was not found. Install it and put it on PATH, or set AGENTFERRY_BIN to its full path.",
			"error",
		);
		return;
	}
	if (result.aborted) {
		present(ctx, "agentferry: command cancelled.", "warning");
		return;
	}
	if (result.timedOut) {
		present(ctx, "agentferry: command timed out.", "error");
		return;
	}
	// Do not echo the invocation: follow tickets and sign-in codes are secrets.
	present(ctx, output(result) || `agentferry: command failed (exit ${result.code}).`, "error");
}

export function createExtension(pi: ExtensionAPI, run: Runner = runAgentFerry): void {
	pi.registerCommand("agentferry", {
		description: "Show or change where this machine's coding-agent auth comes from",
		getArgumentCompletions: (prefix) => {
			const matches = COMMANDS.filter((command) => command.startsWith(prefix));
			return matches.length ? matches.map((value) => ({ value, label: value })) : null;
		},
		handler: async (rawArgs, ctx) => {
			let args: string[];
			try {
				args = parseArguments(rawArgs);
			} catch (error) {
				present(ctx, `agentferry: ${(error as Error).message}.\n${USAGE}`, "error");
				return;
			}

			if (args.length === 0) args = ["status"];
			if (args[0] === "help" || args[0] === "--help" || args[0] === "-h") {
				present(ctx, USAGE, "info");
				return;
			}
			if (!COMMANDS.includes(args[0] as (typeof COMMANDS)[number])) {
				present(ctx, `agentferry: unsupported command ${JSON.stringify(args[0])}.\n${USAGE}`, "error");
				return;
			}
			if (args[0] === "account" && args[1] === "add") {
				present(
					ctx,
					"agentferry account add is interactive. Run it in your terminal; pi cannot forward its credential prompt.",
					"warning",
				);
				return;
			}

			const isLogin = args[0] === "login" && !args.includes("--cancel") && !args.includes("--url");
			if (isLogin && !args.includes("--no-wait")) args.push("--no-wait");
			const timeoutMs = args[0] === "refresh" ? REFRESH_TIMEOUT_MS : COMMAND_TIMEOUT_MS;
			const result = await run(args, { timeoutMs, signal: ctx.signal });
			presentResult(ctx, result);

			if (isLogin && result.code === 0) {
				const status = await run(["status"], { timeoutMs: 10_000, signal: ctx.signal });
				presentResult(ctx, status);
			}
		},
	});

	pi.on("session_start", async (_event, ctx) => {
		const result = await run(["hook", "session-start", "--harness", "pi"], {
			timeoutMs: SESSION_HOOK_TIMEOUT_MS,
			signal: ctx.signal,
		});
		// Missing binaries, stopped daemons and unsupported adapters stay silent.
		if (result.code === 0 && output(result)) present(ctx, output(result), "warning");
	});
}

export default function agentferry(pi: ExtensionAPI): void {
	createExtension(pi);
}
