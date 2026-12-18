/** Writes the payload label to job_runs. */
import { defineJob } from "@robodev-ai/sdk";
import { jobRuns } from "../database";

export default defineJob({
  handler: async ({ db, payload }) => {
    const label = (payload as { label: string }).label;
    await db.insert(jobRuns).values({ label });
  },
});
