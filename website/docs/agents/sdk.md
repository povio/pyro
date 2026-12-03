# Tool-Calling SDK (`@povio/pyro/agent`)

`@povio/pyro/agent` exposes the same 24 browser tools as TypeScript functions for your own model loop against the Anthropic, OpenAI, or Gemini APIs.

## Example (Anthropic SDK)

```ts
import Anthropic from '@anthropic-ai/sdk';
import { INSTRUCTIONS, createBrowserTools, toAnthropicContent, toAnthropicTools } from '@povio/pyro/agent';

const client = new Anthropic();
const browser = createBrowserTools({ allowedOrigins: ['https://shop.example.com'] });
const tools = toAnthropicTools(browser.tools, { strict: true });
const messages: Anthropic.MessageParam[] = [{ role: 'user', content: 'Put the cheapest kettle in the basket.' }];

for (;;) {
  const reply = await client.messages.create({
    model: 'claude-sonnet-4-6',
    max_tokens: 16000,
    system: INSTRUCTIONS,
    tools,
    messages,
  });
  messages.push({ role: 'assistant', content: reply.content });
  const calls = reply.content.filter((b) => b.type === 'tool_use');
  if (!calls.length) break;
  const results = [];
  for (const call of calls) {
    const r = await browser.execute(call.name, call.input);
    results.push({
      type: 'tool_result' as const,
      tool_use_id: call.id,
      content: toAnthropicContent(r.content),
      is_error: r.isError,
    });
  }
  messages.push({ role: 'user', content: results });
}
await browser.close();
```

## Exports

| Export | Meaning |
| --- | --- |
| `createBrowserTools(options)` | Returns `{ tools, execute, close, session }`. Starts the browser on first call. |
| `execute(name, input, { signal })` | Validates input against the tool schema and returns `{ content, isError }` (never throws). |
| `tools` | Provider-neutral tool definitions in a fixed order suited for prompt caching. |
| `toAnthropicTools(tools, { strict })` | Formats tools for the Anthropic Messages API. |
| `toOpenAITools(tools)` | Formats tools for OpenAI strict function calling. |
| `toAnthropicContent(result.content)` | Converts text + base64 screenshot blocks for Anthropic `tool_result`. |
| `toolResultText(result)` | Flattens a result to plain text for text-only APIs. |
| `INSTRUCTIONS` | System prompt instructions for safe, ref-driven browsing (`AGENTS.md`). |

## High-DPI screen capture

For visual pipelines, save lossless PNGs at device pixels while optionally skipping the inline vision preview:

```text
browser_resize          { width: 2056, height: 1200, deviceScaleFactor: 3 }
browser_take_screenshot { filename: "home.png", includeImage: false }
  → home.png: 6168x3600 PNG at device pixels, <bytes>, sha256 <hex>
browser_get_bounding_box { elements: [{ element: "Pricing card", ref: "e12" }] }
  → css.viewport / css.document (CSS px), device.viewport / device.document (x3)
browser_take_screenshot { clip: <css.viewport>, filename: "pricing.png" }
  → cropped capture at full device resolution
```
