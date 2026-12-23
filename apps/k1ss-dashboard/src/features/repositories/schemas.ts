import { z } from "zod";

export const repositorySchema = z
  .string()
  .regex(
    /^[a-z0-9][a-z0-9_-]{0,79}$/,
    "Use up to 80 lowercase letters, digits, hyphens or underscores.",
  );
export const branchSchema = z.object({
  name: z.string(),
  commit: z.string().regex(/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/),
});
export const accessSchema = z.object({ repository: repositorySchema, canPush: z.boolean() });
export const tokenSchema = accessSchema.extend({
  id: z.uuid(),
  createdAt: z.iso.datetime({ offset: true }),
});
export const issuedTokenSchema = tokenSchema.extend({
  token: z.string().regex(/^[A-Za-z0-9_-]{43}$/),
});
export type Token = z.infer<typeof tokenSchema>;
/** A component the server proposes for a Dockerfile of a branch; nothing is saved. */
export const proposalSchema = z.object({
  name: z.string(),
  context: z.string(),
  dockerfile: z.string(),
  port: z.number().int().min(1).max(65535).nullable(),
});
export type Proposal = z.infer<typeof proposalSchema>;
