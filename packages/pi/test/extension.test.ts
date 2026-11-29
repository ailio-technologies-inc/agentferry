import assert from "node:assert/strict";
import test from "node:test";
import type { ExtensionAPI, ExtensionCommandContext, ExtensionContext } from "@earendil-works/pi-coding-agent";
import {
	createExtension,
	parseArguments,
	type CommandResult,
	type RunOptions,
	type Runner,
} from "../index.ts";

type CommandHandler = (args: string, ctx: ExtensionCommandContext) => Promise<void>;
type SessionHandler = (event: Record<string, never>, ctx: ExtensionContext) => Promise<void>;
type Notice = { text: string; level: string };

function success(stdout = ""): CommandResult {
	return { code: 0, stdout, stderr: "" };
}

function setup(run: Runner) {
	let commandHandler: CommandHandler | undefined;
	let sessionHandler: SessionHandler | undefined;
	const pi = {
		registerCommand(_name: string, definition: { handler: CommandHandler }) {
			commandHandler = definition.handler;
		},
		on(name: string, handler: SessionHandler) {
			if (name === "session_start") sessionHandler = handler;
		},
	};
	createExtension(pi as unknown as ExtensionAPI, run);
	const notices: Notice[] = [];
	const ctx = {
		hasUI: true,
		mode: "tui",
		ui: { notify(text: string, level: string) { notices.push({ text, level }); } },
	};

	return {
		notices,
		async command(args: string) {
			const handler = commandHandler;
			assert.ok(handler);
			await handler(args, ctx as unknown as ExtensionCommandContext);
		},
		async sessionStart() {
			const handler = sessionHandler;
			assert.ok(handler);
			await handler({}, ctx as unknown as ExtensionContext);
		},
	};
}

test("parseArguments handles whitespace, quotes, escapes and empty arguments", () => {
	assert.deepEqual(
		parseArguments("follow 'ticket with spaces' \"two words\" escaped\\ value ''"),
		["follow", "ticket with spaces", "two words", "escaped value", ""],
	);
	assert.deepEqual(parseArguments("  "), []);
	assert.throws(() => parseArguments("follow 'unfinished"), /unclosed quote/);
	assert.throws(() => parseArguments("follow trailing\\"), /unfinished escape/);
});

test("the command defaults to status", async () => {
	const calls: { args: string[]; options: RunOptions }[] = [];
	const plugin = setup(async (args, options) => {
		calls.push({ args, options });
		return success("following laptop");
	});
	await plugin.command("");
	assert.deepEqual(calls.map((call) => call.args), [["status"]]);
	assert.equal(calls[0].options.timeoutMs, 30_000);
	assert.deepEqual(plugin.notices, [{ text: "following laptop", level: "info" }]);
});

test("arguments reach the CLI without shell interpretation", async () => {
	const calls: string[][] = [];
	const plugin = setup(async (args) => {
		calls.push(args);
		return success();
	});
	await plugin.command("follow 'ticket;$(not-run)' ");
	assert.deepEqual(calls, [["follow", "ticket;$(not-run)"]]);
});

test("login returns immediately and then reports status", async () => {
	const calls: string[][] = [];
	const plugin = setup(async (args) => {
		calls.push(args);
		return success(args[0] === "login" ? "sign-in opened on laptop" : "sign-in: waiting");
	});
	await plugin.command("login codex");
	assert.deepEqual(calls, [["login", "codex", "--no-wait"], ["status"]]);
	assert.equal(plugin.notices.length, 2);
	assert.equal(plugin.notices[1].text, "sign-in: waiting");
});

test("login cancellation neither adds no-wait nor follows with status", async () => {
	const calls: string[][] = [];
	const plugin = setup(async (args) => {
		calls.push(args);
		return success("cancelled");
	});
	await plugin.command("login --cancel");
	assert.deepEqual(calls, [["login", "--cancel"]]);
});

test("refresh allows the CLI's two-minute refresh window", async () => {
	const options: RunOptions[] = [];
	const plugin = setup(async (_args, runOptions) => {
		options.push(runOptions);
		return success("refreshed");
	});
	await plugin.command("refresh --force");
	assert.equal(options[0].timeoutMs, 150_000);
});

test("session start checks the pi credential and surfaces only its warning", async () => {
	const calls: string[][] = [];
	const plugin = setup(async (args) => {
		calls.push(args);
		return success("agentferry: this machine's pi credential is stale");
	});
	await plugin.sessionStart();
	assert.deepEqual(calls, [["hook", "session-start", "--harness", "pi"]]);
	assert.deepEqual(plugin.notices, [
		{ text: "agentferry: this machine's pi credential is stale", level: "warning" },
	]);
});

test("a missing daemon or failed session hook never interrupts startup", async () => {
	const plugin = setup(async () => ({ code: 3, stdout: "", stderr: "agentferry: not running" }));
	await plugin.sessionStart();
	assert.deepEqual(plugin.notices, []);
});

test("CLI errors are shown without echoing secret arguments", async () => {
	const plugin = setup(async () => ({ code: 1, stdout: "", stderr: "agentferry: no sign-in is running" }));
	await plugin.command("login-code super-secret-code");
	assert.equal(plugin.notices[0].level, "error");
	assert.equal(plugin.notices[0].text, "agentferry: no sign-in is running");
	assert.ok(!plugin.notices[0].text.includes("super-secret-code"));
});

test("a missing binary gets an installation hint", async () => {
	const plugin = setup(async () => ({ code: 1, stdout: "", stderr: "", errorCode: "ENOENT" }));
	await plugin.command("status");
	assert.match(plugin.notices[0].text, /AGENTFERRY_BIN/);
});

test("interactive account add is left to the terminal", async () => {
	let ran = false;
	const plugin = setup(async () => {
		ran = true;
		return success();
	});
	await plugin.command("account add");
	assert.equal(ran, false);
	assert.match(plugin.notices[0].text, /interactive/);
});

test("unsupported and malformed commands do not execute", async () => {
	let runs = 0;
	const plugin = setup(async () => {
		runs += 1;
		return success();
	});
	await plugin.command("daemon");
	await plugin.command("follow 'unterminated");
	assert.equal(runs, 0);
	assert.match(plugin.notices[0].text, /unsupported command/);
	assert.match(plugin.notices[1].text, /unclosed quote/);
});
