CREATE TABLE `users` (
  `id` char(36) PRIMARY KEY,
  `email` varchar(120) NOT NULL UNIQUE
);

CREATE TABLE `invoices` (
  `id` char(36) PRIMARY KEY,
  `user_id` char(36) NOT NULL REFERENCES `users`(`id`) ON DELETE CASCADE,
  `total` numeric(10,2) NOT NULL DEFAULT 0,
  `paid_at` datetime
);

ALTER TABLE `accounts` ADD COLUMN `plan` text NOT NULL DEFAULT 'free';
ALTER TABLE `accounts` ADD COLUMN `flags` json NOT NULL;
ALTER TABLE `accounts` DROP COLUMN `legacy`;
ALTER TABLE `accounts` MODIFY COLUMN `seats` bigint NOT NULL;
DROP TABLE `old_things`;
