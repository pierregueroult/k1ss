import '@k1ss/components/styles.css'

import { ThemeProvider } from '@k1ss/components/theme-provider'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { RouterProvider } from '@tanstack/react-router'
import { router } from './router.ts'

const root = document.getElementById('root');
if (!root) throw new Error('root not found');

createRoot(root).render(
  <StrictMode>
    <ThemeProvider defaultTheme="system" storageKey="k1ss-dashboard-theme">
      <RouterProvider router={router} />
    </ThemeProvider>
  </StrictMode>,
)
