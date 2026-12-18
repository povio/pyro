-- robodev:baseline 2026-12-01
-- The schema of robodev/database.ts when migrations were enabled. Already applied; never edit.
CREATE TABLE "notes" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  "text" text NOT NULL,
  "createdAt" timestamp with time zone DEFAULT now()
);

CREATE TABLE "job_runs" (
  "id" uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  "label" text NOT NULL,
  "createdAt" timestamp with time zone DEFAULT now()
);
