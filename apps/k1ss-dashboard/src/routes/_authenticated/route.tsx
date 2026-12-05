import { Badge } from '@k1ss/components/badge'
import { Button, buttonVariants } from '@k1ss/components/button'
import { useMutation, useQuery } from '@tanstack/react-query'
import { createFileRoute, Link, Navigate, Outlet, useMatches } from '@tanstack/react-router'
import { authApi, identityQuery } from '../../features/auth/api'
import { RequestError } from '../../features/auth/components/forms'
import { SessionStatus } from '../../features/auth/components/session-status'
import { IdentityContext, useEndSession } from '../../features/auth/hooks/identity'
import { roleLabels } from '../../features/auth/schemas'
import type { Identity } from '../../features/auth/schemas'

export const Route = createFileRoute('/_authenticated')({
  component: DashboardLayout,
})

function DashboardLayout() {
  const identity = useQuery(identityQuery)
  const isSettings = useMatches({
    select: (matches) => matches.some((match) => match.routeId === '/_authenticated/settings'),
  })
  if (identity.data === undefined) {
    return <SessionStatus error={identity.error} fetching={identity.isFetching} retry={() => void identity.refetch()} />
  }
  if (!identity.data) {
    return <Navigate to="/login" search={{ redirect: isSettings ? '/settings' : undefined }} replace />
  }

  return (
    <IdentityContext.Provider value={identity.data}>
      <DashboardShell key={identity.data.session.id} identity={identity.data} />
    </IdentityContext.Provider>
  )
}

function DashboardShell({ identity }: { identity: Identity }) {
  const endSession = useEndSession()
  const signOut = useMutation({ mutationFn: authApi.signOut, onSuccess: endSession })

  return (
    <div className="min-h-svh bg-muted/40">
      <header className="border-b bg-background">
        <div className="mx-auto flex max-w-6xl flex-wrap items-center gap-x-7 gap-y-3 px-5 py-4 sm:px-8">
          <Link to="/" aria-label="k1ss dashboard" className="text-2xl leading-none font-semibold tracking-[-0.06em]">k1ss<span className="text-primary">.</span></Link>
          <nav aria-label="Main navigation" className="order-last flex w-full gap-1 sm:order-none sm:w-auto">
            <Link
              to="/"
              activeOptions={{ exact: true }}
              activeProps={{ className: buttonVariants({ variant: 'secondary' }) }}
              inactiveProps={{ className: buttonVariants({ variant: 'ghost' }) }}
            >
              Dashboard
            </Link>
            <Link
              to="/settings"
              activeProps={{ className: buttonVariants({ variant: 'secondary' }) }}
              inactiveProps={{ className: buttonVariants({ variant: 'ghost' }) }}
            >
              Settings
            </Link>
          </nav>
          <div className="ml-auto flex items-center gap-3">
            <Badge variant="outline">{roleLabels[identity.user.role]}</Badge>
            <Button type="button" variant="outline" onClick={() => signOut.mutate()} disabled={signOut.isPending}>
              {signOut.isPending ? 'Signing out…' : 'Sign out'}
            </Button>
          </div>
        </div>
      </header>
      <main className="mx-auto grid max-w-6xl gap-5 px-5 py-9 sm:px-8 sm:py-12">
        <RequestError error={signOut.error} />
        <Outlet />
      </main>
    </div>
  )
}
