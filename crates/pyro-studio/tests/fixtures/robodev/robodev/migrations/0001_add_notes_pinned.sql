ALTER TABLE "notes" ADD COLUMN "pinned" boolean NOT NULL DEFAULT false;
CREATE INDEX "notes_pinned_idx" ON "notes" ("pinned");
