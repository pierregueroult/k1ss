import { Avatar, AvatarFallback } from "@k1ss/components/avatar";
import { Badge } from "@k1ss/components/badge";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@k1ss/components/dropdown-menu";
import { IconLogout, IconSelector } from "@k1ss/components/icons";
import {
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from "@k1ss/components/sidebar";
import { useMutation } from "@tanstack/react-query";

import { authApi } from "../../auth/api";
import { RequestError } from "../../auth/components/forms";
import { useEndSession, useIdentity } from "../../auth/hooks/identity";
import { roleLabels } from "../../auth/schemas";
import type { User } from "../../auth/schemas";

export function DashboardUserMenu() {
  const { user } = useIdentity();
  const { isMobile } = useSidebar();
  const endSession = useEndSession();
  const signOut = useMutation({ mutationFn: authApi.signOut, onSuccess: endSession });
  const label = signOut.isPending ? "Signing out…" : "Sign out";

  return (
    <SidebarMenu>
      <SidebarMenuItem>
        <DropdownMenu>
          <DropdownMenuTrigger
            render={
              <SidebarMenuButton
                size="lg"
                className="aria-expanded:bg-sidebar-accent aria-expanded:text-sidebar-accent-foreground"
              />
            }
          >
            <UserSummary user={user} />
            <IconSelector aria-hidden="true" className="ms-auto" />
          </DropdownMenuTrigger>
          <DropdownMenuContent
            side={isMobile ? "top" : "right"}
            align="end"
            sideOffset={8}
            className="w-64 max-w-(--available-width)"
          >
            <DropdownMenuGroup>
              <DropdownMenuLabel className="text-popover-foreground flex items-center gap-2 font-normal">
                <UserSummary user={user} />
                <Badge variant="outline">{roleLabels[user.role]}</Badge>
              </DropdownMenuLabel>
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
            <DropdownMenuItem disabled={signOut.isPending} onClick={() => signOut.mutate()}>
              <IconLogout aria-hidden="true" />
              {label}
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
        <RequestError error={signOut.error} />
      </SidebarMenuItem>
    </SidebarMenu>
  );
}

function UserSummary({ user }: { user: User }) {
  const initials = user.name
    .trim()
    .split(/\s+/)
    .slice(0, 2)
    .map((part) => Array.from(part)[0])
    .join("")
    .toLocaleUpperCase();

  return (
    <>
      <Avatar aria-hidden="true" className="size-8 shrink-0 rounded-lg">
        <AvatarFallback className="rounded-lg">{initials}</AvatarFallback>
      </Avatar>
      <span className="grid min-w-0 flex-1 text-start leading-tight">
        <span className="truncate text-sm font-medium">{user.name}</span>
        <span className="text-muted-foreground truncate text-xs">{user.email}</span>
      </span>
    </>
  );
}
