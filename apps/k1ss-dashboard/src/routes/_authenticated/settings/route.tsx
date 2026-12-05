import { createFileRoute } from '@tanstack/react-router'
import { PasswordSettings, ProfileSettings } from '../../../features/auth/components/account-settings'
import { useIdentity } from '../../../features/auth/hooks/identity'
import { canManageUsers } from '../../../features/auth/schemas'
import { SessionSettings } from '../../../features/auth/components/session-settings'

export const Route = createFileRoute('/_authenticated/settings')({
  component: Settings,
})

function Settings() {
  const { user } = useIdentity()
  return (
    <div className="grid gap-7">
      <div>
        <h1 className="text-3xl font-semibold tracking-tight">Settings</h1>
        <p className="mt-1 text-sm text-muted-foreground">Manage your account and active sessions.</p>
      </div>
      <div className="grid items-start gap-5 lg:grid-cols-[minmax(0,0.9fr)_minmax(0,1.1fr)]">
        <div className="grid gap-5">
          {canManageUsers(user.role) && <ProfileSettings />}
          <PasswordSettings />
        </div>
        <SessionSettings />
      </div>
    </div>
  )
}
