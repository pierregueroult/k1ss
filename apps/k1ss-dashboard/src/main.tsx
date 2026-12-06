import "@k1ss/components/styles.css";
import { ThemeProvider } from "@k1ss/components/theme-provider";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { retryQuery } from "./features/auth/api";
import { router } from "./router.ts";

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: retryQuery } } });

const root = document.getElementById("root");
if (!root) throw new Error("root not found");

createRoot(root).render(
  <StrictMode>
    <ThemeProvider defaultTheme="system" storageKey="k1ss-dashboard-theme">
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </ThemeProvider>
  </StrictMode>,
);
