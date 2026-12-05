import { buttonVariants } from '@k1ss/components/button'
import { createRootRoute, Link, Outlet } from '@tanstack/react-router'

export const Route = createRootRoute({
  component: DashboardLayout,
  notFoundComponent: NotFound,
})

function DashboardLayout() {
  return (
    <>
      <nav aria-label="Main navigation" className="flex gap-2 border-b px-6 py-4">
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
      <main className="p-6">
        <Outlet />
      </main>
    </>
  )
}

function NotFound() {
  return (
    <>
      <h1>Page not found</h1>
      <Link to="/" className={buttonVariants({ variant: 'link' })}>
        Back to dashboard
      </Link>
    </>
  )
}
