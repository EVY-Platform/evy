/**
 * EVY browser integration for Pi (prototype: staged by the live approval probe only, never by a
 * production profile).
 *
 * Gives Pi four tools over a disposable Chromium that runs in its own container, and puts EVY's
 * check inside the browser, in front of every request:
 *
 * - The browser session auto-attaches to every target with `waitForDebuggerOnStart`, so a new
 *   tab or pop-up is paused before its first request. The target is resumed only after
 *   `Fetch.enable` succeeded on it.
 * - Chromium then pauses each request (`Fetch.requestPaused`), including every hop of a redirect
 *   and a form's POST with its body. The integration asks EVY with the final URL, method and
 *   body, and continues the request only on an allow. Anything else, an unreachable or failing
 *   decision included, fails the request with `BlockedByClient` before it leaves the browser.
 *
 * A tool call alone cannot be the check: a public link can redirect to an account page, a click
 * can open a pop-up, and a form's recipient can change after it was reviewed. The request the
 * browser is about to send is the only place all three are visible.
 *
 * No npm dependency: Node's own `WebSocket` and `fetch` speak the DevTools protocol. Every value
 * (endpoints, credential, tool names, texts) comes from the JSON file named by
 * `EVY_BROWSER_CONFIG`, written by the host for this launch.
 */
import { readFileSync } from "node:fs";

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

type Config = {
	runtime: string;
	/** The browser's DevTools HTTP origin. */
	cdp_url: string;
	decision_url: string;
	authorization: string;
	timeout_ms: number;
	/** How long the browser must stay quiet before a tool reports the page. */
	settle_ms: number;
	outcomes: { allow: string };
	/** The operation name EVY is asked about. */
	operation: string;
	block_reason: string;
	tools: Record<"open" | "fill" | "click" | "close", { name: string; description: string }>;
};

type Message = { id?: number; method?: string; params?: any; result?: any; error?: any; sessionId?: string };

const AUTO_ATTACH = { autoAttach: true, waitForDebuggerOnStart: true, flatten: true };

function loadConfig(): Config {
	const path = process.env.EVY_BROWSER_CONFIG;
	if (!path) throw new Error("EVY_BROWSER_CONFIG is not set");
	return JSON.parse(readFileSync(path, "utf8")) as Config;
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

class Browser {
	private socket?: WebSocket;
	private nextId = 0;
	private readonly waiting = new Map<number, { resolve: (value: any) => void; reject: (error: Error) => void }>();
	/** Gated page sessions: session id -> target id. */
	private readonly pages = new Map<string, string>();
	private active?: string;
	private deciding = 0;
	private blocked: string[] = [];

	constructor(private readonly config: Config) {}

	private async connect(): Promise<void> {
		if (this.socket) return;
		const version = (await (await fetch(`${this.config.cdp_url}/json/version`)).json()) as {
			webSocketDebuggerUrl: string;
		};
		const socket = new WebSocket(version.webSocketDebuggerUrl);
		await new Promise<void>((resolve, reject) => {
			socket.onopen = () => resolve();
			socket.onerror = () => reject(new Error("the browser is not reachable"));
		});
		socket.onmessage = (event) => void this.receive(JSON.parse(String(event.data)) as Message);
		this.socket = socket;
		await this.send("Target.setAutoAttach", AUTO_ATTACH);
	}

	private send(method: string, params: object = {}, sessionId?: string): Promise<any> {
		const id = ++this.nextId;
		return new Promise((resolve, reject) => {
			this.waiting.set(id, { resolve, reject });
			this.socket!.send(JSON.stringify({ id, method, params, sessionId }));
		});
	}

	private async receive(message: Message): Promise<void> {
		if (message.id !== undefined) {
			const waiter = this.waiting.get(message.id);
			this.waiting.delete(message.id);
			if (message.error) waiter?.reject(new Error(message.error.message));
			else waiter?.resolve(message.result);
			return;
		}
		if (message.method === "Target.attachedToTarget") {
			const { sessionId, targetInfo } = message.params;
			try {
				await this.send("Fetch.enable", { patterns: [{ urlPattern: "*" }] }, sessionId);
				await this.send("Target.setAutoAttach", AUTO_ATTACH, sessionId);
			} catch {
				return; // not gated: the target stays paused and never sends a request
			}
			if (targetInfo.type === "page") this.pages.set(sessionId, targetInfo.targetId);
			await this.send("Runtime.runIfWaitingForDebugger", {}, sessionId).catch(() => undefined);
		} else if (message.method === "Target.detachedFromTarget") {
			this.pages.delete(message.params.sessionId);
		} else if (message.method === "Fetch.requestPaused") {
			await this.gate(message.params, message.sessionId);
		}
	}

	/** EVY's check on one request the browser is about to send. */
	private async gate(paused: any, sessionId: string | undefined): Promise<void> {
		this.deciding++;
		const { requestId, request } = paused;
		let allowed = false;
		try {
			let body = request.postData;
			if (body === undefined && request.hasPostData) {
				body = (await this.send("Fetch.getRequestPostData", { requestId }, sessionId)).postData;
			}
			const response = await fetch(this.config.decision_url, {
				method: "POST",
				headers: { "content-type": "application/json", authorization: this.config.authorization },
				body: JSON.stringify({
					runtime: this.config.runtime,
					tool: this.config.operation,
					url: request.url,
					method: request.method,
					resource: paused.resourceType,
					redirect: paused.redirectedRequestId !== undefined,
					body,
				}),
				signal: AbortSignal.timeout(this.config.timeout_ms),
			});
			const answer = response.ok ? ((await response.json()) as { decision?: unknown }) : {};
			allowed = answer.decision === this.config.outcomes.allow;
		} catch {
			allowed = false;
		}
		if (!allowed) this.blocked.push(request.url);
		const verdict = allowed
			? this.send("Fetch.continueRequest", { requestId }, sessionId)
			: this.send("Fetch.failRequest", { requestId, errorReason: this.config.block_reason }, sessionId);
		await verdict.catch(() => undefined);
		this.deciding--;
	}

	/** Waits until no request is being decided for two quiet periods in a row. */
	private async settle(): Promise<void> {
		for (let quiet = 0; quiet < 2; ) {
			await sleep(this.config.settle_ms);
			quiet = this.deciding === 0 ? quiet + 1 : 0;
		}
	}

	private session(targetId: string | undefined): string {
		for (const [sessionId, target] of this.pages) if (target === targetId) return sessionId;
		throw new Error("no open tab");
	}

	private async evaluate(sessionId: string, expression: string, userGesture = false): Promise<any> {
		const result = await this.send("Runtime.evaluate", { expression, returnByValue: true, userGesture }, sessionId);
		return result.result?.value;
	}

	/** Every open tab's address and text, and the requests EVY blocked since the last report. */
	private async report(): Promise<string> {
		await this.settle();
		const tabs = [];
		for (const sessionId of this.pages.keys()) {
			const page = "({ url: location.href, text: document.body ? document.body.innerText : '' })";
			tabs.push(await this.evaluate(sessionId, page).catch(() => undefined));
		}
		const blocked = this.blocked;
		this.blocked = [];
		return JSON.stringify({ tabs: tabs.filter(Boolean), blocked });
	}

	async open(url: string): Promise<string> {
		await this.connect();
		const { targetId } = await this.send("Target.createTarget", { url: "about:blank" });
		while (![...this.pages.values()].includes(targetId)) await sleep(this.config.settle_ms);
		this.active = targetId;
		await this.send("Page.navigate", { url }, this.session(targetId));
		return this.report();
	}

	async fill(selector: string, value: string): Promise<string> {
		const set = `(() => { document.querySelector(${JSON.stringify(selector)}).value = ${JSON.stringify(value)}; })()`;
		await this.evaluate(this.session(this.active), set);
		return this.report();
	}

	async click(selector: string): Promise<string> {
		const click = `(() => { document.querySelector(${JSON.stringify(selector)}).click(); })()`;
		await this.evaluate(this.session(this.active), click, true);
		return this.report();
	}

	async close(): Promise<string> {
		for (const targetId of new Set(this.pages.values())) {
			await this.send("Target.closeTarget", { targetId }).catch(() => undefined);
		}
		await this.settle();
		return this.report();
	}
}

export default function (pi: ExtensionAPI) {
	const config = loadConfig();
	const browser = new Browser(config);
	const text = { type: "string" };
	const tool = (
		key: keyof Config["tools"],
		properties: Record<string, object>,
		run: (params: Record<string, string>) => Promise<string>,
	) =>
		pi.registerTool({
			name: config.tools[key].name,
			label: config.tools[key].name,
			description: config.tools[key].description,
			parameters: { type: "object", properties, required: Object.keys(properties) } as any,
			async execute(_toolCallId: string, params: any) {
				return { content: [{ type: "text", text: await run(params) }], details: {} };
			},
		} as any);

	tool("open", { url: text }, (params) => browser.open(params.url));
	tool("fill", { selector: text, value: text }, (params) => browser.fill(params.selector, params.value));
	tool("click", { selector: text }, (params) => browser.click(params.selector));
	tool("close", {}, () => browser.close());
}
