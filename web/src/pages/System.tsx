import { useMutation, useQuery } from "@connectrpc/connect-query";
import { useRef, useState, type FormEvent } from "react";
import {
  Alert,
  Button,
  Card,
  ConfirmButton,
  Dpma,
  Field,
  Input,
  KeyValue,
  PageHeader,
  Toggle,
} from "../components/ui";
import { AuthService } from "../gen/opendeskphone/v1/auth_pb";
import { NetworkService } from "../gen/opendeskphone/v1/network_pb";
import { Capability } from "../gen/opendeskphone/v1/status_pb";
import { SystemService, type McpServer } from "../gen/opendeskphone/v1/system_pb";
import { dateTime } from "../lib/format";
import { modelName } from "../lib/labels";
import { getSession, setSession } from "../lib/session";
import { device } from "../lib/device";
import { useStatus } from "../lib/status";
import { EhsPortCard, MetricsSwitch, SshCard, WebSwitch } from "./Ssh";
import { ErrorNote } from "./common";
import { FirmwareCard } from "./Firmware";
import { SettingsCard, viaDpma, type Item } from "./Settings";

/// The form that changes the web password.
function PasswordForm() {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const [done, setDone] = useState(false);
  const change = useMutation(AuthService.method.changePassword, {
    onSuccess: () => {
      setCurrent("");
      setNext("");
      setAgain("");
      setDone(true);
      const s = getSession();
      if (s.status === "authenticated")
        setSession({ status: "authenticated", info: { ...s.info, defaultPassword: false } });
    },
  });
  const mismatch = again !== "" && next !== again;
  function submit(e: FormEvent) {
    e.preventDefault();
    setDone(false);
    if (!mismatch) change.mutate({ currentPassword: current, newPassword: next });
  }
  return (
    <form onSubmit={submit} className="space-y-4">
      <Field label="Current password">
        <Input
          type="password"
          autoComplete="current-password"
          required
          value={current}
          onChange={(e) => setCurrent(e.target.value)}
        />
      </Field>
      <Field label="New password">
        <Input
          type="password"
          autoComplete="new-password"
          required
          minLength={4}
          value={next}
          onChange={(e) => setNext(e.target.value)}
        />
      </Field>
      <Field
        label="Confirm new password"
        hint={mismatch ? <span className="text-red-600">Passwords do not match.</span> : undefined}
      >
        <Input
          type="password"
          autoComplete="new-password"
          required
          value={again}
          onChange={(e) => setAgain(e.target.value)}
        />
      </Field>
      <ErrorNote error={change.error} />
      {done && <Alert tone="green" title="Password changed." />}
      <Button type="submit" variant="primary" busy={change.isPending} disabled={mismatch}>
        Change Password
      </Button>
    </form>
  );
}

const time: Item[] = [
  { id: "time.time_zone", label: "Time zone", type: "text", placeholder: "America/Chicago" },
  { id: "time.ntp_server", label: "NTP server", type: "text" },
  {
    id: "time.ntp_resync_seconds",
    label: "NTP interval (seconds)",
    type: "number",
    min: 60,
    max: 604800,
  },
  { id: "time.ntp_prefer_option42", label: "Use NTP server from DHCP", type: "bool" },
];

const logging: Item[] = [
  {
    id: "logging.level",
    label: "Log level",
    type: "choice",
    options: [
      ["LOG_LEVEL_ERROR", "Error"],
      ["LOG_LEVEL_WARNING", "Warning"],
      ["LOG_LEVEL_INFORMATION", "Info"],
      ["LOG_LEVEL_DEBUG", "Debug"],
    ],
  },
  { id: "logging.enabled", label: "Remote syslog", type: "bool" },
  { id: "logging.server", label: "Syslog server", type: "text" },
  { id: "logging.port", label: "Syslog port", type: "number", min: 1, max: 65535 },
];

function DateTime() {
  const { status, elapsed } = useStatus();
  const sys = status?.system;
  const dev = device(sys);
  const [error, setError] = useState<unknown>();
  const opts = { onError: setError, onSuccess: () => setError(undefined) };
  const setTime = useMutation(SystemService.method.setTime, opts);
  const sync = useMutation(NetworkService.method.syncTime, opts);
  return (
    <SettingsCard title="Date and Time" items={time}>
      <ErrorNote error={error} />
      <KeyValue
        rows={[
          ["Time", sys ? dateTime(Number(sys.unixTime) + elapsed) : ""],
          ["NTP", sys ? (sys.timeSynced ? "Synced" : "Not synced") : ""],
        ]}
      />
      {dev.can(Capability.SET_TIME) && (
        <div className="flex flex-wrap gap-2">
          <Button size="sm" onClick={() => sync.mutate({})} busy={sync.isPending}>
            Sync Now
          </Button>
          <Button
            size="sm"
            onClick={() => setTime.mutate({ unixSecs: BigInt(Math.floor(Date.now() / 1000)) })}
            busy={setTime.isPending}
          >
            Use Browser Time
          </Button>
        </div>
      )}
    </SettingsCard>
  );
}

function Backup() {
  const sys = useStatus().status?.system;
  const model = modelName(sys?.model);
  const backups = device(sys).can(Capability.BACKUP);
  const [error, setError] = useState<unknown>();
  const [restored, setRestored] = useState(false);
  const file = useRef<HTMLInputElement>(null);
  const opts = { onError: setError };
  const reset = useMutation(SystemService.method.factoryReset, opts);
  const backup = useMutation(SystemService.method.createBackup, opts);
  const restore = useMutation(SystemService.method.restoreBackup, opts);

  async function download() {
    setError(undefined);
    const r = await backup.mutateAsync({});
    const url = URL.createObjectURL(
      new Blob([r.archive as BlobPart], { type: "application/gzip" }),
    );
    const a = document.createElement("a");
    a.href = url;
    a.download = r.filename;
    a.click();
    URL.revokeObjectURL(url);
  }
  async function upload(f: File) {
    setError(undefined);
    setRestored(false);
    await restore.mutateAsync({ archive: new Uint8Array(await f.arrayBuffer()) });
    setRestored(true);
  }

  return (
    <Card title={backups ? "Backup and Reset" : "Reset"} className="lg:col-span-2">
      <div className="space-y-4">
        <ErrorNote error={error} />
        {restored && <Alert tone="green" title="Backup restored. Reboot to apply." />}
        <div className="flex flex-wrap gap-2">
          {backups && (
            <>
              <Button onClick={download} busy={backup.isPending}>
                Download Backup
              </Button>
              <input
                ref={file}
                type="file"
                accept=".gz,.tgz,application/gzip"
                className="hidden"
                onChange={(e) =>
                  e.target.files?.[0] &&
                  upload(e.target.files[0]).finally(() => (e.target.value = ""))
                }
              />
              <Button onClick={() => file.current?.click()} busy={restore.isPending}>
                Restore Backup
              </Button>
              <div className="flex-1" />
            </>
          )}
          <ConfirmButton
            label="Factory Reset"
            title="Factory reset?"
            message={
              sys?.storageFault
                ? "This formats the settings storage, which also erases the stock firmware's settings and certificates. No copy is kept for a return to stock."
                : undefined
            }
            confirmLabel="Factory Reset"
            requireText={model || "RESET"}
            onConfirm={() => reset.mutateAsync({ confirm: model })}
          />
        </div>
      </div>
    </Card>
  );
}

function McpCard() {
  const [mcp, setMcp] = useState<McpServer>();
  const [error, setError] = useState<unknown>();
  const [password, setPassword] = useState("");
  const loaded = useQuery(SystemService.method.getMcpServer, {});
  const done = (r: { mcpServer?: McpServer }) => {
    setError(undefined);
    setMcp(r.mcpServer);
  };
  const enable = useMutation(SystemService.method.setMcpEnabled, {
    onSuccess: done,
    onError: setError,
  });
  const setPw = useMutation(SystemService.method.setMcpPassword, {
    onSuccess: (r: { mcpServer?: McpServer }) => (done(r), setPassword("")),
    onError: setError,
  });

  const server = mcp ?? loaded.data?.mcpServer;
  const enabled = server?.enabled;
  const pwDpma = viaDpma(
    server && { locked: server.passwordLocked, source: server.passwordSource },
  );
  const pwDisabled = !server || server.passwordLocked;

  function submit(e: FormEvent) {
    e.preventDefault();
    setPw.mutate({ password });
  }

  return (
    <Card title="MCP Server">
      <div className="space-y-4">
        <ErrorNote error={error ?? loaded.error} />
        <Dpma on={viaDpma(enabled)}>
          <Toggle
            label="Enabled"
            checked={enabled?.value ?? false}
            disabled={!server || enabled?.locked || enable.isPending}
            onChange={(v) => enable.mutate({ enabled: v })}
          />
        </Dpma>
        <KeyValue
          rows={[
            ["Address", `${window.location.origin}/mcp`],
            ["Password", server ? (server.hasPassword ? "Set" : "Not set") : ""],
          ]}
        />
        <Dpma on={pwDpma}>
          <form onSubmit={submit} className="flex flex-wrap gap-2">
            <Input
              type="password"
              aria-label="New password"
              placeholder="New password"
              autoComplete="new-password"
              required
              minLength={4}
              maxLength={128}
              value={password}
              disabled={pwDisabled}
              onChange={(e) => setPassword(e.target.value)}
              className="flex-1"
            />
            <Button type="submit" variant="primary" busy={setPw.isPending} disabled={pwDisabled}>
              Set Password
            </Button>
            {server?.hasPassword &&
              (pwDisabled ? (
                <Button disabled>Remove Password</Button>
              ) : (
                <ConfirmButton
                  variant="secondary"
                  label="Remove Password"
                  title="Remove the MCP password?"
                  confirmLabel="Remove"
                  onConfirm={() => setPw.mutateAsync({ password: "" })}
                />
              ))}
          </form>
        </Dpma>
      </div>
    </Card>
  );
}

export function System() {
  const dev = device(useStatus().status?.system);
  return (
    <>
      <PageHeader title="System" />
      <div className="grid items-start gap-5 lg:grid-cols-2">
        <div className="space-y-5">
          <FirmwareCard />
          {/* The default-password notice links here. */}
          <div id="web-ui" className="scroll-mt-20">
            <Card title="Web UI">
              <div className="space-y-4">
                {dev.can(Capability.WEB_SWITCH) ? (
                  <>
                    <WebSwitch />
                    <div className="border-t border-slate-100 pt-4 dark:border-slate-800">
                      <PasswordForm />
                    </div>
                  </>
                ) : (
                  <PasswordForm />
                )}
              </div>
            </Card>
          </div>
          {dev.can(Capability.SERIAL_CONSOLE) && <EhsPortCard />}
        </div>
        <div className="space-y-5">
          <DateTime />
          <SettingsCard title="Logging" items={logging} after={<MetricsSwitch />} />
          {dev.can(Capability.MCP) && <McpCard />}
        </div>
        {dev.can(Capability.SSH) && <SshCard />}
        <Backup />
      </div>
    </>
  );
}
