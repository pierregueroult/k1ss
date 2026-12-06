import { z } from "zod";

export const roleSchema = z.enum(["owner", "admin", "member"]);
export const assignableRoleSchema = z.enum(["admin", "member"]);

export const roleLabels = {
  owner: "Owner",
  admin: "Admin",
  member: "Member",
} satisfies Record<z.infer<typeof roleSchema>, string>;

export function canManageUsers(role: z.infer<typeof roleSchema>) {
  return role === "owner" || role === "admin";
}

const dateTime = z.iso.datetime({ offset: true });
const identifier = z.string().min(1);
const email = z.string().trim().max(254).pipe(z.email("Enter a valid email address."));
const byteLength = (value: string) => new TextEncoder().encode(value).length;
const password = z
  .string()
  .min(1, "Enter your password.")
  .refine((value) => byteLength(value) <= 1024, "Password must be at most 1024 bytes.");
const newPassword = password.refine(
  (value) => Array.from(value).length >= 12,
  "Use at least 12 characters.",
);
const name = z
  .string()
  .trim()
  .min(1, "Enter a name.")
  .refine((value) => Array.from(value).length <= 100, "Use at most 100 characters.")
  .refine((value) => !/\p{Cc}/u.test(value), "Remove control characters from the name.");

export const signInSchema = z.object({ email, password, rememberMe: z.boolean() });
export const createUserSchema = z.object({
  name,
  email,
  password: newPassword,
  role: assignableRoleSchema,
});
export const managedUserSchema = createUserSchema.extend({
  role: roleSchema,
  password: newPassword.optional(),
  revokeSessions: z.boolean(),
});

export const changePasswordSchema = z.object({
  currentPassword: password,
  newPassword,
  revokeOtherSessions: z.boolean(),
});
export const updateUserSchema = z.object({ name });
export const revokeSessionSchema = z.object({ token: identifier });

export const userSchema = z.object({
  id: identifier,
  name: z.string(),
  email: z.string(),
  emailVerified: z.boolean(),
  role: roleSchema,
  createdAt: dateTime,
  updatedAt: dateTime,
});

export const sessionSchema = z.object({
  id: identifier,
  token: identifier,
  userId: identifier,
  expiresAt: dateTime,
  ipAddress: z.string().nullable(),
  userAgent: z.string().nullable(),
  createdAt: dateTime,
  updatedAt: dateTime,
});

export const identitySchema = z
  .object({
    user: userSchema,
    session: sessionSchema,
  })
  .refine(({ user, session }) => user.id === session.userId);

export const successSchema = z.object({ success: z.literal(true) });
export const errorSchema = z.object({ message: z.string().min(1) });

export type Identity = z.infer<typeof identitySchema>;
export type User = z.infer<typeof userSchema>;
export type Session = z.infer<typeof sessionSchema>;
