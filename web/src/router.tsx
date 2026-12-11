import { createRootRoute, createRoute, createRouter } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { Layout } from "./components/Layout";
import { Accounts } from "./pages/Accounts";
import { Alarms } from "./pages/Alarms";
import { Apps } from "./pages/Apps";
import { Bluetooth } from "./pages/Bluetooth";
import { Calls } from "./pages/Calls";
import { Contacts } from "./pages/Contacts";
import { Dashboard } from "./pages/Dashboard";
import { Lines } from "./pages/Lines";
import { Logs } from "./pages/Logs";
import { Network } from "./pages/Network";
import { Provisioning } from "./pages/Provisioning";
import { Screen } from "./pages/Screen";
import { Preferences } from "./pages/Settings";
import { System } from "./pages/System";

// The terminal emulator is large; it loads only when the Shell page opens.
const LazyShell = /* @__PURE__ */ lazy(() => import("./pages/Shell"));
function Shell() {
  return (
    <Suspense fallback={null}>
      <LazyShell />
    </Suspense>
  );
}

const root = createRootRoute({ component: Layout });
const page = <P extends string>(path: P, component: () => React.JSX.Element) =>
  createRoute({ getParentRoute: () => root, path, component });

const shared = [
  page("/", Dashboard),
  page("/accounts", Accounts),
  page("/lines", Lines),
  page("/network", Network),
  page("/provisioning", Provisioning),
  page("/system", System),
  page("/logs", Logs),
] as const;

function phonePages() {
  return [
    page("/calls", Calls),
    page("/contacts", Contacts),
    page("/preferences", Preferences),
    page("/bluetooth", Bluetooth),
    page("/alarms", Alarms),
    page("/apps", Apps),
    page("/screen", Screen),
    page("/shell", Shell),
  ] as const;
}

// The compact build leaves the desk phone's pages out of the bundle (the
// mode is compared here, not through lib/device, so that the bundler drops
// the other branch); the routes keep their types for links in shared
// pages.
type All = [...typeof shared, ...ReturnType<typeof phonePages>];
const routeTree = root.addChildren(
  (import.meta.env.MODE === "compact" ? shared : [...shared, ...phonePages()]) as All,
);

export const router = createRouter({ routeTree, defaultPreload: false });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
