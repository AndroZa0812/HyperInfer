import { marked } from 'marked';
import katex from 'katex';
import DOMPurify from 'dompurify';
import hljs from 'highlight.js';

export type RichBlock =
	| { type: 'thinking'; content: string; complete: boolean }
	| { type: 'mermaid'; code: string; complete: boolean }
	| { type: 'code'; lang: string; code: string; complete: boolean; highlightedHtml: string }
	| { type: 'markdown'; html: string };

function escapeHtml(text: string): string {
	return text
		.replace(/&/g, '&amp;')
		.replace(/</g, '&lt;')
		.replace(/>/g, '&gt;')
		.replace(/"/g, '&quot;')
		.replace(/'/g, '&#39;');
}

export function sanitizeHtml(dirty: string): string {
	if (typeof window === 'undefined') {
		return escapeHtml(dirty);
	}
	return DOMPurify.sanitize(dirty, {
		ADD_TAGS: [
			'math', 'semantics', 'mrow', 'mi', 'mo', 'mn', 'msup', 'msub',
			'mfrac', 'msqrt', 'mspace', 'mtext', 'annotation', 'mtable',
			'mtr', 'mtd', 'mover', 'munder', 'munderover'
		],
		ADD_ATTR: ['aria-hidden', 'encoding', 'xmlns', 'style', 'class', 'target', 'rel'],
		FORBID_TAGS: ['script', 'iframe', 'object', 'embed', 'form']
	});
}

export function sanitizeSvg(dirtySvg: string): string {
	if (typeof window === 'undefined') {
		return escapeHtml(dirtySvg);
	}
	return DOMPurify.sanitize(dirtySvg, {
		USE_PROFILES: { svg: true, svgFilters: true },
		ADD_TAGS: ['foreignObject'],
		FORBID_TAGS: ['script', 'iframe', 'object', 'embed']
	});
}

export function highlightCode(code: string, lang: string): string {
	if (typeof window === 'undefined') {
		return escapeHtml(code);
	}
	let highlighted: string;
	if (lang && hljs.getLanguage(lang)) {
		highlighted = hljs.highlight(code, { language: lang, ignoreIllegals: true }).value;
	} else {
		highlighted = escapeHtml(code);
	}
	return DOMPurify.sanitize(highlighted, {
		ALLOWED_TAGS: ['span'],
		ALLOWED_ATTR: ['class']
	});
}

export function renderMathInProse(text: string): string {
	const placeholders: Record<string, string> = {};
	let counter = 0;

	function addPlaceholder(html: string): string {
		const key = `HYPERCODEMATHPH${counter++}TOKEN`;
		placeholders[key] = html;
		return key;
	}

	let processed = text;

	// Protect inline code spans
	const codeSpans: string[] = [];
	processed = processed.replace(/`([^`]+)`/g, (match, code) => {
		const key = `HYPERCODECODEPH${codeSpans.length}TOKEN`;
		codeSpans.push(`\`${code}\``);
		return key;
	});

	// Display math: $$...$$
	let result = '';
	let i = 0;
	while (i < processed.length) {
		const openIdx = processed.indexOf('$$', i);
		if (openIdx === -1) {
			result += processed.slice(i);
			break;
		}
		result += processed.slice(i, openIdx);
		const closeIdx = processed.indexOf('$$', openIdx + 2);
		if (closeIdx === -1) {
			result += processed.slice(openIdx);
			break;
		}
		const expr = processed.slice(openIdx + 2, closeIdx);
		const katexHtml = katex.renderToString(expr.trim(), {
			displayMode: true,
			throwOnError: false,
			strict: false
		});
		const wrapped = `<div class="katex-display-wrapper" data-testid="katex-block">${katexHtml}</div>`;
		result += addPlaceholder(wrapped);
		i = closeIdx + 2;
	}
	processed = result;

	// Inline math: $...$ (not preceded/followed by space, not purely digits)
	result = '';
	i = 0;
	while (i < processed.length) {
		const openIdx = processed.indexOf('$', i);
		if (openIdx === -1) {
			result += processed.slice(i);
			break;
		}
		result += processed.slice(i, openIdx);
		// Check opening $ is not followed by whitespace or $
		if (openIdx + 1 >= processed.length || /\s/.test(processed[openIdx + 1]) || processed[openIdx + 1] === '$') {
			result += '$';
			i = openIdx + 1;
			continue;
		}
		// Find closing $ on same line
		let lineEnd = processed.indexOf('\n', openIdx);
		if (lineEnd === -1) lineEnd = processed.length;
		const closeIdx = processed.indexOf('$', openIdx + 1);
		if (closeIdx === -1 || closeIdx >= lineEnd) {
			result += '$';
			i = openIdx + 1;
			continue;
		}
		// Check closing $ is not preceded by whitespace
		if (/\s/.test(processed[closeIdx - 1])) {
			result += '$';
			i = openIdx + 1;
			continue;
		}
		const expr = processed.slice(openIdx + 1, closeIdx);
		if (!expr || /^\d[\d,.]*$/.test(expr)) {
			result += '$';
			i = openIdx + 1;
			continue;
		}
		const katexHtml = katex.renderToString(expr.trim(), {
			displayMode: false,
			throwOnError: false,
			strict: false
		});
		const wrapped = `<span class="katex-inline-wrapper" data-testid="katex-inline">${katexHtml}</span>`;
		result += addPlaceholder(wrapped);
		i = closeIdx + 1;
	}
	processed = result;

	// Restore code spans
	processed = processed.replace(/HYPERCODECODEPH(\d+)TOKEN/g, (match, idx) => codeSpans[parseInt(idx, 10)]);

	// Parse markdown
	let html = marked.parse(processed, { gfm: true, breaks: true, async: false }) as string;

	// Restore KaTeX placeholders
	for (const [key, value] of Object.entries(placeholders)) {
		html = html.split(key).join(value);
	}

	return sanitizeHtml(html);
}

const THINK_OPEN = '<think>';
const THINK_CLOSE = '</think>';

export function parseRichBlocks(input: string): RichBlock[] {
	const blocks: RichBlock[] = [];

	// Split thinking sections
	let remaining = input;
	while (true) {
		const thinkOpen = remaining.indexOf(THINK_OPEN);
		if (thinkOpen === -1) break;

		if (thinkOpen > 0) {
			const prose = remaining.slice(0, thinkOpen);
			blocks.push(...parseProseBlocks(prose));
		}

		const thinkClose = remaining.indexOf(THINK_CLOSE, thinkOpen + THINK_OPEN.length);
		if (thinkClose === -1) {
			blocks.push({
				type: 'thinking',
				content: remaining.slice(thinkOpen + THINK_OPEN.length),
				complete: false
			});
			remaining = '';
			break;
		}

		blocks.push({
			type: 'thinking',
			content: remaining.slice(thinkOpen + THINK_OPEN.length, thinkClose),
			complete: true
		});
		remaining = remaining.slice(thinkClose + THINK_CLOSE.length);
	}

	if (remaining) {
		blocks.push(...parseProseBlocks(remaining));
	}

	return blocks;
}

function parseProseBlocks(text: string): RichBlock[] {
	const blocks: RichBlock[] = [];
	const lines = text.split('\n');
	let i = 0;
	let proseLines: string[] = [];

	function flushProse() {
		const prose = proseLines.join('\n').trim();
		if (prose) {
			blocks.push({ type: 'markdown', html: renderMathInProse(prose) });
		}
		proseLines = [];
	}

	while (i < lines.length) {
		const line = lines[i];
		if (line.startsWith('```')) {
			flushProse();
			const fenceLang = line.slice(3).trim();
			const fenceLines: string[] = [];
			i++;
			let closed = false;
			while (i < lines.length) {
				if (lines[i].startsWith('```')) {
					closed = true;
					i++;
					break;
				}
				fenceLines.push(lines[i]);
				i++;
			}
			const code = fenceLines.join('\n');
			if (fenceLang.toLowerCase() === 'mermaid') {
				blocks.push({ type: 'mermaid', code, complete: closed });
			} else {
				blocks.push({
					type: 'code',
					lang: fenceLang || 'text',
					code,
					complete: closed,
					highlightedHtml: highlightCode(code, fenceLang)
				});
			}
		} else {
			proseLines.push(line);
			i++;
		}
	}

	flushProse();
	return blocks;
}
