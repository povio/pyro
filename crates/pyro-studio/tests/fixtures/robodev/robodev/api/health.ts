/** GET /api/health */
import { defineApi, z } from "@robodev-ai/sdk";

export const get = defineApi({
  response: z.object({ ok: z.literal(true) }),
  handler: async () => ({ ok: true as const }),
});
