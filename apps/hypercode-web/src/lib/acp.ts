import type {
	AcpMappedEvent,
	JsonRpcMessage,
	JsonRpcNotification,
	JsonRpcRequest,
	JsonRpcResponse,
	HypercodeUpdateParams,
	PermissionRequest,
	PermissionRequestParams,
	PromptBlock,
	SessionUpdateParams
} from './types';

/// Extension method carrying HyperCode UI events over ACP.
export const EXTENSION_UPDATE_METHOD = '_hypercode/update';

interface Deferred {
	resolve: (value: unknown) => void;
	reject: (reason: unknown) => void;
}

export class AcpClient {
	private ws: WebSocket | null = null;
	private nextId = 1;
	private pending = new Map<number, Deferred>();
	/// toolCallId -> tool name, so tool_call_update can report it.
	private toolNames = new Map<string, string>();
	private closed = false;
	private opts: {
		onUpdate: (event: AcpMappedEvent) => void;
		onPermission: (req: PermissionRequest) => void;
		onClose: () => void;
	} | null = null;

	connect(opts: {
		onUpdate: (event: AcpMappedEvent) => void;
		onPermission: (req: PermissionRequest) => void;
		onClose: () => void;
	}): Promise<void> {
		this.opts = opts;
		this.closed = false;
		const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
		const url = `${proto}//${window.location.host}/api/acp`;
		return new Promise((resolve, reject) => {
			let opened = false;
			this.ws = new WebSocket(url);
			this.ws.onopen = () => {
				opened = true;
				resolve();
			};
			this.ws.onerror = (e) => reject(e);
			this.ws.onmessage = (e) => this.handleMessage(e);
			this.ws.onclose = () => {
				this.handleClose();
				// A socket closed before it opened never settles otherwise.
				if (!opened) reject(new Error('ACP connection closed before open'));
			};
		});
	}

	/// True when the socket can actually send (OPEN, not closed).
	get isConnected(): boolean {
		return !!this.ws && !this.closed && this.ws.readyState === WebSocket.OPEN;
	}

	/// Guarded send: ws.send throws on a CONNECTING/CLOSING socket.
	private send(msg: JsonRpcRequest | JsonRpcNotification | JsonRpcResponse): boolean {
		if (!this.isConnected || !this.ws) return false;
		this.ws.send(JSON.stringify(msg));
		return true;
	}

	request(method: string, params: unknown): Promise<unknown> {
		if (!this.isConnected) {
			return Promise.reject(new Error('ACP client not connected'));
		}
		const id = this.nextId++;
		const msg: JsonRpcRequest = { jsonrpc: '2.0', id, method, params };
		return new Promise((resolve, reject) => {
			// Register BEFORE sending so a synchronous reply cannot race us.
			this.pending.set(id, { resolve, reject });
			if (!this.send(msg)) {
				this.pending.delete(id);
				reject(new Error('ACP client not connected'));
			}
		});
	}

	initialize(): Promise<{ protocolVersion: number }> {
		return this.request('initialize', {
			protocolVersion: 1,
			clientCapabilities: {
				_meta: { hypercode: { extensions: [EXTENSION_UPDATE_METHOD] } }
			}
		}) as Promise<{
			protocolVersion: number;
		}>;
	}

	async newSession(cwd: string): Promise<string> {
		const res = (await this.request('session/new', { cwd })) as { sessionId: string };
		return res.sessionId;
	}

	async loadSession(id: string, cwd: string): Promise<void> {
		await this.request('session/load', { sessionId: id, cwd });
	}

	prompt(id: string, blocks: PromptBlock[]): Promise<{ stopReason: string }> {
		return this.request('session/prompt', {
			sessionId: id,
			prompt: blocks
		}) as Promise<{ stopReason: string }>;
	}

	/// Returns false when the socket could not carry the notification.
	cancel(id: string): boolean {
		const msg: JsonRpcNotification = {
			jsonrpc: '2.0',
			method: 'session/cancel',
			params: { sessionId: id }
		};
		return this.send(msg);
	}

	/// Returns false when the socket could not carry the reply.
	respondPermission(requestId: number, optionId: string | null): boolean {
		const outcome =
			optionId === null
				? { outcome: 'cancelled' }
				: { outcome: 'selected', optionId };
		const msg: JsonRpcResponse = {
			jsonrpc: '2.0',
			id: requestId,
			result: { outcome }
		};
		return this.send(msg);
	}

	close(): void {
		this.closed = true;
		for (const [, deferred] of this.pending) {
			deferred.reject(new Error('ACP client closed'));
		}
		this.pending.clear();
		if (this.ws) {
			this.ws.close();
			this.ws = null;
		}
	}

	private handleMessage(e: MessageEvent): void {
		let msg: JsonRpcMessage;
		try {
			msg = JSON.parse(e.data);
		} catch {
			return;
		}
		if (matchResponse(this.pending, msg)) return;
		if (isNotification(msg) && msg.method === 'session/update') {
			this.handleSessionUpdate(msg.params as SessionUpdateParams);
		} else if (isNotification(msg) && msg.method === EXTENSION_UPDATE_METHOD) {
			const params = msg.params as Partial<HypercodeUpdateParams> | null;
			// Malformed extension params are ignored, never thrown.
			if (params?.sessionId && params.event) {
				this.opts?.onUpdate({
					type: 'hypercode_event',
					sessionId: params.sessionId,
					event: params.event
				});
			}
		} else if (isRequest(msg) && msg.method === 'session/request_permission') {
			this.opts?.onPermission({
				...(msg.params as PermissionRequestParams),
				requestId: msg.id as number
			});
		}
	}

	private handleSessionUpdate(params: SessionUpdateParams): void {
		const update = params.update;
		switch (update.sessionUpdate) {
			case 'agent_message_chunk':
				this.opts?.onUpdate({
					type: 'assistant_delta',
					sessionId: params.sessionId,
					text: update.content.text
				});
				break;
			case 'user_message_chunk':
				this.opts?.onUpdate({
					type: 'user_message',
					sessionId: params.sessionId,
					text: update.content.text
				});
				break;
			case 'tool_call': {
				const [name, target] = parseToolTitle(update.title);
				this.toolNames.set(update.toolCallId, name);
				this.opts?.onUpdate({
					type: 'tool_started',
					sessionId: params.sessionId,
					toolCallId: update.toolCallId,
					toolName: name,
					target
				});
				break;
			}
			case 'tool_call_update': {
				const name = this.toolNames.get(update.toolCallId) ?? '';
				this.toolNames.delete(update.toolCallId);
				const text = update.content
					.map((b) => b.content.text)
					.join('');
				this.opts?.onUpdate({
					type: 'tool_executed',
					sessionId: params.sessionId,
					toolCallId: update.toolCallId,
					toolName: name,
					output: text,
					isError: update.status === 'failed'
				});
				break;
			}
			// Unknown update kinds are ignored (resilience)
		}
	}

	private handleClose(): void {
		this.closed = true;
		for (const [, deferred] of this.pending) {
			deferred.reject(new Error('ACP connection closed'));
		}
		this.pending.clear();
		this.opts?.onClose();
	}
}

function isRequest(msg: JsonRpcMessage): msg is JsonRpcRequest {
	return 'method' in msg && 'id' in msg;
}

function isNotification(msg: JsonRpcMessage): msg is JsonRpcNotification {
	return 'method' in msg && !('id' in msg);
}

export function matchResponse(
	pending: Map<number, Deferred>,
	msg: JsonRpcMessage
): boolean {
	if (!('id' in msg) || 'method' in msg) return false;
	const deferred = pending.get(msg.id);
	if (!deferred) return false;
	pending.delete(msg.id);
	if ('error' in msg && msg.error) {
		deferred.reject(new Error(msg.error.message));
	} else {
		deferred.resolve(msg.result);
	}
	return true;
}

export function flattenPrompt(blocks: PromptBlock[]): string {
	return blocks
		.map((b) => {
			switch (b.type) {
				case 'text':
					return b.text;
				case 'resource': {
					// The catch-all PromptBlock member widens this; narrow it back.
					const res = (b as { resource?: { uri: string; text?: string } }).resource;
					return res?.text ?? res?.uri ?? '';
				}
				case 'resource_link':
					return b.uri;
				default:
					return '';
			}
		})
		.join(' ');
}

function parseToolTitle(title: string): [string, string] {
	const paren = title.indexOf('(');
	if (paren === -1) return [title, ''];
	return [title.slice(0, paren).trim(), title.slice(paren + 1, -1).trim()];
}