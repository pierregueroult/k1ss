import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from "@k1ss/components/sidebar";
import { Link } from "@tanstack/react-router";

import { useIdentity } from "../../auth/hooks/identity";
import { canManageUsers } from "../../auth/schemas";
import { navigation } from "../navigation";
import { DashboardUserMenu } from "./dashboard-user-menu";

export function DashboardSidebar() {
  const { user } = useIdentity();
  const groups = navigation.filter(
    ({ label }) => label !== "Management" || canManageUsers(user.role),
  );
  const { setOpenMobile } = useSidebar();

  return (
    <Sidebar variant="inset">
      <SidebarContent className="py-2">
        <nav aria-label="Main navigation">
          {groups.map(({ label, items }) => (
            <SidebarGroup key={label}>
              <SidebarGroupLabel>{label}</SidebarGroupLabel>
              <SidebarGroupContent>
                <SidebarMenu>
                  {items.map(({ label: name, to, icon: Icon }) => (
                    <SidebarMenuItem key={to}>
                      <SidebarMenuButton
                        render={
                          <Link
                            to={to}
                            activeProps={{ "data-active": "" }}
                            onClick={() => setOpenMobile(false)}
                          />
                        }
                      >
                        <Icon aria-hidden="true" />
                        <span>{name}</span>
                      </SidebarMenuButton>
                    </SidebarMenuItem>
                  ))}
                </SidebarMenu>
              </SidebarGroupContent>
            </SidebarGroup>
          ))}
        </nav>
      </SidebarContent>
      <SidebarFooter>
        <DashboardUserMenu />
      </SidebarFooter>
    </Sidebar>
  );
}
