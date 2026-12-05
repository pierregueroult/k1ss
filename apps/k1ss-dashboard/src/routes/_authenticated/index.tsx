import { Badge } from '@k1ss/components/badge'
import { Card, CardContent, CardHeader } from '@k1ss/components/card'
import { createFileRoute, Link } from '@tanstack/react-router'
import { CreateUser } from '../../features/auth/components/create-user'
import { useIdentity } from '../../features/auth/hooks/identity'
import { canManageUsers, roleLabels } from '../../features/auth/schemas'

export const Route = createFileRoute('/_authenticated/')({
  component: Dashboard,
})

function Dashboard() {
  const { user } = useIdentity()

  return (
    <div className="grid gap-7">
      <div>
        <h1 className="text-3xl font-semibold tracking-tight">Dashboard</h1>
        <p className="mt-1 text-sm text-muted-foreground">Signed in as {user.name}.</p>
      </div>
      <div className="grid items-start gap-5 lg:grid-cols-[minmax(0,0.8fr)_minmax(0,1.2fr)]">
        <Card>
          <CardHeader><h2 className="text-base font-semibold">Your account</h2></CardHeader>
          <CardContent className="grid gap-4">
            <dl className="grid gap-3 text-sm">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <dt className="text-muted-foreground">Email</dt>
                <dd className="break-all font-medium">{user.email}</dd>
              </div>
              <div className="flex items-center justify-between gap-2">
                <dt className="text-muted-foreground">Role</dt>
                <dd><Badge variant="secondary">{roleLabels[user.role]}</Badge></dd>
              </div>
            </dl>
            <Link to="/settings" className="w-fit font-medium text-primary underline-offset-4 hover:underline">
              Account settings
            </Link>
          </CardContent>
        </Card>
        {canManageUsers(user.role) && <CreateUser />}
      </div>
    </div>
  )
}
