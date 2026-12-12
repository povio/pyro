/** GET/POST /api/echo — reflects query, params and body so parsing differences show up. */
import { defineApi, z } from "@robodev-ai/sdk";

export const get = defineApi({
  query: z.object({ q: z.string().optional(), n: z.coerce.number().optional() }),
  handler: async ({ query }) => ({ query }),
});

export const post = defineApi({
  body: z.object({ value: z.unknown() }),
  handler: async ({ body }) => ({ body }),
});
