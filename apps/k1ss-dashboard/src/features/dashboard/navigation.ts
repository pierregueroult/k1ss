import {
  IconActivity,
  IconApps,
  IconGitBranch,
  IconServer,
  IconSettings,
  IconStack2,
  IconUsers,
  IconWorld,
} from "@k1ss/components/icons";

export const navigation = [
  {
    label: "Infrastructure",
    items: [
      { label: "Fleet", to: "/fleet", icon: IconServer },
      { label: "Clusters", to: "/clusters", icon: IconStack2 },
      { label: "Domains", to: "/domains", icon: IconWorld },
    ],
  },
  {
    label: "Delivery",
    items: [
      { label: "Repositories", to: "/repositories", icon: IconGitBranch },
      { label: "Applications", to: "/applications", icon: IconApps },
    ],
  },
  {
    label: "Operations",
    items: [{ label: "Observability", to: "/observability", icon: IconActivity }],
  },
  {
    label: "Management",
    items: [{ label: "Users", to: "/users", icon: IconUsers }],
  },
  {
    label: "System",
    items: [{ label: "Settings", to: "/settings", icon: IconSettings }],
  },
] as const;

export function dashboardRedirect(path: string | undefined) {
  return navigation.flatMap(({ items }) => [...items]).find(({ to }) => to === path)?.to;
}
