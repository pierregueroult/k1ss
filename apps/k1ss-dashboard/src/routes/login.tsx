import { useQuery } from '@tanstack/react-query'
import { createFileRoute, Navigate } from '@tanstack/react-router'
import { z } from 'zod'
import { identityQuery } from '../features/auth/api'
import { Login } from '../features/auth/components/login'
import { SessionStatus } from '../features/auth/components/session-status'

export const Route = createFileRoute('/login')({
  validateSearch: z.object({ redirect: z.enum(['/', '/settings']).optional().catch(undefined) }),
  component: LoginPage,
})

function LoginPage() {
  const identity = useQuery(identityQuery)
  const { redirect } = Route.useSearch()

  if (identity.data === undefined) {
    return <SessionStatus error={identity.error} fetching={identity.isFetching} retry={() => void identity.refetch()} />
  }
  if (identity.data) return <Navigate to={redirect ?? '/'} replace />
  return <Login />
}
