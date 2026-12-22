import {
  IconActivity,
  IconApps,
  IconBolt,
  IconDatabase,
  IconDatabaseExport,
  IconGitBranch,
  IconKey,
  IconListDetails,
  IconNetwork,
  IconRocket,
  IconRouter,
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
      { label: "Network", to: "/network", icon: IconNetwork },
      { label: "Gateways", to: "/gateways", icon: IconRouter },
      { label: "Domains", to: "/domains", icon: IconWorld },
      { label: "Storage", to: "/storage", icon: IconDatabase },
    ],
  },
  {
    label: "Delivery",
    items: [
      { label: "Repositories", to: "/repositories", icon: IconGitBranch },
      { label: "Applications", to: "/applications", icon: IconApps },
      { label: "Deployments", to: "/deployments", icon: IconRocket },
      { label: "Secrets", to: "/secrets", icon: IconKey },
    ],
  },
  {
    label: "Operations",
    items: [
      { label: "Observability", to: "/observability", icon: IconActivity },
      { label: "Backups", to: "/backups", icon: IconDatabaseExport },
      { label: "Automations", to: "/automations", icon: IconBolt },
      { label: "Activity", to: "/activity", icon: IconListDetails },
    ],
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
