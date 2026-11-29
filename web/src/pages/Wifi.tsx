import { create, type MessageInitShape } from "@bufbuild/protobuf";
import { useMutation } from "@connectrpc/connect-query";
import { useId, useState, type FormEvent, type ReactNode } from "react";
import {
  Badge,
  Button,
  Card,
  ConfirmButton,
  Empty,
  Field,
  Input,
  KeyValue,
  Modal,
  Select,
  Spinner,
} from "../components/ui";
import { Icons } from "../components/icons";
import {
  NetworkService,
  SaveWifiNetworkRequestSchema,
  Uplink,
  WifiFailure,
  WifiIpv4Schema,
  WifiSecurity,
  WifiState,
  type NetworkStatus,
  type WifiAccessPoint,
  type WifiIpv4,
  type WifiSavedNetwork,
  type WifiStatus,
} from "../gen/opendeskphone/v1/network_pb";
import {
  label,
  uplinkNames,
  wifiFailureNames,
  wifiSecurityNames,
  wifiStateNames,
} from "../lib/labels";
import { ErrorNote } from "./common";

function band(mhz: number): string {
  if (mhz < 3000) return "2.4 GHz";
  if (mhz < 5925) return "5 GHz";
  return "6 GHz";
}

function SignalBars({ dbm }: { dbm: number }) {
  const level = dbm >= -55 ? 4 : dbm >= -65 ? 3 : dbm >= -75 ? 2 : 1;
  return (
    <svg
      viewBox="0 0 16 16"
      className="size-4 shrink-0 text-slate-700 dark:text-slate-300"
      role="img"
      aria-label={`${dbm} dBm`}
    >
      {[0, 1, 2, 3].map((i) => (
        <rect
          key={i}
          x={i * 4 + 0.5}
          y={12 - i * 3.5}
          width="3"
          height={3.5 + i * 3.5}
          rx="0.75"
          fill="currentColor"
          opacity={i < level ? 1 : 0.25}
        />
      ))}
    </svg>
  );
}

function stateTone(state: WifiState) {
  switch (state) {
    case WifiState.CONNECTED:
      return "green";
    case WifiState.CONNECTING:
      return "amber";
    case WifiState.FAILED:
      return "red";
    default:
      return "gray";
  }
}

function failureText(w: WifiStatus): string {
  const reason = wifiFailureNames[w.failure] ?? WifiFailure[w.failure];
  return w.failureDetail ? `${reason}: ${w.failureDetail}` : reason;
}

function addressing(a: WifiIpv4 | undefined): string {
  if (!a || a.dhcp) return "DHCP";
  return `Static ${a.staticIp}`;
}

/// The address settings of one network, laid out like the Ethernet ones.
function Ipv4Fields({ value, onChange }: { value: WifiIpv4; onChange: (v: WifiIpv4) => void }) {
  const name = useId();
  const set = <K extends keyof WifiIpv4>(k: K, v: WifiIpv4[K]) => onChange({ ...value, [k]: v });
  const mode = (dhcp: boolean, text: string) => (
    <label className="flex items-center gap-2 text-sm">
      <input
        type="radio"
        name={name}
        className="size-4 accent-brand-600"
        checked={value.dhcp === dhcp}
        onChange={() => set("dhcp", dhcp)}
      />
      <span className="text-slate-700 dark:text-slate-300">{text}</span>
    </label>
  );
  const text = (
    k: "staticIp" | "subnetMask" | "gateway" | "primaryDns" | "secondaryDns",
    text: string,
  ) => (
    <Field label={text}>
      <Input value={value[k]} onChange={(e) => set(k, e.target.value)} />
    </Field>
  );
  return (
    <div className="space-y-4">
      <div className="flex w-fit gap-6">
        {mode(false, "Static")}
        {mode(true, "DHCP")}
      </div>
      {!value.dhcp && (
        <div className="grid gap-4 sm:grid-cols-2">
          {text("staticIp", "IP address")}
          {text("subnetMask", "Subnet mask")}
          {text("gateway", "Gateway")}
          {text("primaryDns", "Primary DNS")}
          {text("secondaryDns", "Secondary DNS")}
        </div>
      )}
    </div>
  );
}

function PassphraseField({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <Field label="Passphrase" hint="8 to 63 characters">
      <Input
        type="password"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        autoComplete="off"
        autoFocus
        minLength={8}
        maxLength={64}
      />
    </Field>
  );
}

/// A form in a modal that saves a network and closes once saved.
function SaveModal({
  title,
  action = "Save",
  submit,
  onClose,
  children,
  ready = true,
}: {
  title: string;
  action?: string;
  submit: () => MessageInitShape<typeof SaveWifiNetworkRequestSchema>;
  onClose: () => void;
  children: ReactNode;
  ready?: boolean;
}) {
  const save = useMutation(NetworkService.method.saveWifiNetwork);
  const id = useId();
  function onSubmit(e: FormEvent) {
    e.preventDefault();
    save.mutate(submit(), { onSuccess: onClose });
  }
  return (
    <Modal
      title={title}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" form={id} variant="primary" busy={save.isPending} disabled={!ready}>
            {action}
          </Button>
        </>
      }
    >
      <form id={id} onSubmit={onSubmit} className="space-y-4">
        <ErrorNote error={save.error} />
        {children}
      </form>
    </Modal>
  );
}

function JoinModal({ ap, onClose }: { ap: WifiAccessPoint; onClose: () => void }) {
  const [passphrase, setPassphrase] = useState("");
  return (
    <SaveModal
      title={`Join ${ap.ssid}`}
      action="Join"
      onClose={onClose}
      ready={passphrase !== ""}
      submit={() => ({ ssid: ap.ssid, security: ap.security, passphrase, ipv4: { dhcp: true } })}
    >
      <PassphraseField value={passphrase} onChange={setPassphrase} />
    </SaveModal>
  );
}

function HiddenModal({ onClose }: { onClose: () => void }) {
  const [ssid, setSsid] = useState("");
  const [security, setSecurity] = useState(WifiSecurity.WPA2_PERSONAL);
  const [passphrase, setPassphrase] = useState("");
  const [ipv4, setIpv4] = useState(() => create(WifiIpv4Schema, { dhcp: true }));
  const secured = security === WifiSecurity.WPA2_PERSONAL;
  return (
    <SaveModal
      title="Add Hidden Network"
      onClose={onClose}
      ready={ssid !== "" && (!secured || passphrase !== "")}
      submit={() => ({
        ssid,
        security,
        passphrase: secured ? passphrase : undefined,
        hidden: true,
        ipv4,
      })}
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <Field label="Network name">
          <Input
            value={ssid}
            onChange={(e) => setSsid(e.target.value)}
            maxLength={32}
            autoFocus
            autoComplete="off"
          />
        </Field>
        <Field label="Security">
          <Select
            value={security}
            onChange={(e) => setSecurity(Number(e.target.value) as WifiSecurity)}
          >
            <option value={WifiSecurity.WPA2_PERSONAL}>WPA2</option>
            <option value={WifiSecurity.OPEN}>Open</option>
          </Select>
        </Field>
      </div>
      {secured && <PassphraseField value={passphrase} onChange={setPassphrase} />}
      <div className="border-t border-slate-100 pt-4 dark:border-slate-800">
        <Ipv4Fields value={ipv4} onChange={setIpv4} />
      </div>
    </SaveModal>
  );
}

function Ipv4Modal({ n, onClose }: { n: WifiSavedNetwork; onClose: () => void }) {
  const [ipv4, setIpv4] = useState(() => n.ipv4 ?? create(WifiIpv4Schema, { dhcp: true }));
  return (
    <SaveModal
      title={`IP Settings for ${n.ssid}`}
      onClose={onClose}
      submit={() => ({ ssid: n.ssid, security: n.security, hidden: n.hidden, ipv4 })}
    >
      <Ipv4Fields value={ipv4} onChange={setIpv4} />
    </SaveModal>
  );
}

function Name({ title, detail }: { title: string; detail: ReactNode }) {
  return (
    <div className="min-w-0">
      <p className="truncate text-sm font-medium">{title}</p>
      <p className="truncate text-xs text-slate-500 dark:text-slate-400">{detail}</p>
    </div>
  );
}

const list = "divide-y divide-slate-100 dark:divide-slate-800";
const row = "flex flex-wrap items-center justify-between gap-3 py-3 first:pt-0 last:pb-0";

type Dialog =
  | { kind: "join"; ap: WifiAccessPoint }
  | { kind: "hidden" }
  | { kind: "ipv4"; n: WifiSavedNetwork };

/// Wi-Fi on the Network page, while the Wi-Fi interface exists.
export function WifiSection({
  net,
  onError,
}: {
  net: NetworkStatus;
  onError: (e: unknown) => void;
}) {
  const opts = { onError, onSuccess: () => onError(undefined) };
  const scan = useMutation(NetworkService.method.scanWifi, opts);
  const save = useMutation(NetworkService.method.saveWifiNetwork, opts);
  const connect = useMutation(NetworkService.method.connectWifiNetwork, opts);
  const forget = useMutation(NetworkService.method.forgetWifiNetwork);
  const [dialog, setDialog] = useState<Dialog>();
  const close = () => setDialog(undefined);

  const w = net.wifi!;
  const onWifi = net.uplink === Uplink.WIFI;
  const joined =
    w.state === WifiState.CONNECTING || w.state === WifiState.CONNECTED ? w.ssid : undefined;
  const saved = new Set(w.saved.map((n) => n.ssid));
  const join = (ap: WifiAccessPoint) => {
    if (ap.security === WifiSecurity.OPEN)
      save.mutate({ ssid: ap.ssid, security: ap.security, ipv4: { dhcp: true } });
    else setDialog({ kind: "join", ap });
  };

  return (
    <>
      <Card
        title="Wi-Fi"
        actions={
          <Badge tone={stateTone(w.state)}>
            {label(wifiStateNames, w.state, WifiState[w.state])}
          </Badge>
        }
      >
        <div className="space-y-4">
          <KeyValue
            rows={[
              ["In use", label(uplinkNames, net.uplink, Uplink[net.uplink])],
              ["Network", w.ssid],
              [
                "Signal",
                w.state === WifiState.CONNECTED && `${w.signalDbm} dBm, ${band(w.freqMhz)}`,
              ],
              ["Access point", w.bssid && <span className="font-mono">{w.bssid}</span>],
              ...(w.state === WifiState.FAILED
                ? ([["Problem", failureText(w)]] as [string, ReactNode][])
                : []),
            ]}
          />
          {!onWifi && (
            <p className="text-xs text-slate-500 dark:text-slate-400">
              The phone uses Wi-Fi when the LAN port has no link.
            </p>
          )}
        </div>
      </Card>

      <div className="grid gap-5 lg:grid-cols-2">
        <Card
          title="Saved Networks"
          actions={
            <Button size="sm" onClick={() => setDialog({ kind: "hidden" })}>
              <Icons.plus className="size-4" />
              Hidden Network
            </Button>
          }
        >
          {w.saved.length === 0 ? (
            <Empty>No saved networks</Empty>
          ) : (
            <ul className={list}>
              {w.saved.map((n) => (
                <li key={n.ssid} className={row}>
                  <Name
                    title={n.ssid}
                    detail={[
                      label(wifiSecurityNames, n.security, WifiSecurity[n.security]),
                      n.hidden && "Hidden",
                      addressing(n.ipv4),
                    ]
                      .filter(Boolean)
                      .map((x, i) => (
                        <span key={i}>
                          {i > 0 && " · "}
                          {x}
                        </span>
                      ))}
                  />
                  <div className="flex flex-wrap items-center gap-2">
                    {n.provisioned && <Badge tone="blue">From server</Badge>}
                    {joined === n.ssid ? (
                      <Badge tone={stateTone(w.state)}>
                        {label(wifiStateNames, w.state, WifiState[w.state])}
                      </Badge>
                    ) : (
                      <span title={onWifi ? undefined : "Used when the LAN port has no link"}>
                        <Button
                          size="sm"
                          disabled={!onWifi}
                          busy={connect.isPending && connect.variables?.ssid === n.ssid}
                          onClick={() => connect.mutate({ ssid: n.ssid })}
                        >
                          Connect
                        </Button>
                      </span>
                    )}
                    {!n.provisioned && (
                      <>
                        <Button size="sm" onClick={() => setDialog({ kind: "ipv4", n })}>
                          IP Settings
                        </Button>
                        <ConfirmButton
                          size="sm"
                          variant="secondary"
                          label="Forget"
                          title={`Forget ${n.ssid}?`}
                          confirmLabel="Forget"
                          onConfirm={() => forget.mutateAsync({ ssid: n.ssid })}
                        />
                      </>
                    )}
                  </div>
                </li>
              ))}
            </ul>
          )}
        </Card>

        <Card
          title="Available Networks"
          actions={
            <>
              {w.scanning && <Spinner className="size-4" />}
              <Button size="sm" disabled={w.scanning} onClick={() => scan.mutate({})}>
                Scan
              </Button>
            </>
          }
        >
          {w.found.length === 0 ? (
            <Empty>
              {w.scanAgeSecs === undefined ? "Scan to find networks" : "No networks found"}
            </Empty>
          ) : (
            <ul className={list}>
              {w.found.map((ap) => {
                const supported = ap.security !== WifiSecurity.UNSUPPORTED;
                return (
                  <li key={ap.ssid} className={row}>
                    <div
                      className={
                        supported
                          ? "flex min-w-0 items-center gap-3"
                          : "flex min-w-0 items-center gap-3 opacity-50"
                      }
                    >
                      <SignalBars dbm={ap.signalDbm} />
                      <Name
                        title={ap.ssid}
                        detail={`${wifiSecurityNames[ap.security] ?? WifiSecurity[ap.security]} · ${band(ap.freqMhz)}`}
                      />
                    </div>
                    <div className="flex shrink-0 items-center gap-3">
                      <span className="text-xs tabular-nums text-slate-500 dark:text-slate-400">
                        {ap.signalDbm} dBm
                      </span>
                      {saved.has(ap.ssid) ? (
                        <Badge>Saved</Badge>
                      ) : (
                        <span
                          title={
                            supported ? undefined : "The phone joins only open and WPA2 networks"
                          }
                        >
                          <Button
                            size="sm"
                            disabled={!supported}
                            busy={save.isPending && save.variables?.ssid === ap.ssid}
                            onClick={() => join(ap)}
                          >
                            Join
                          </Button>
                        </span>
                      )}
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </Card>
      </div>

      {dialog?.kind === "join" && <JoinModal ap={dialog.ap} onClose={close} />}
      {dialog?.kind === "hidden" && <HiddenModal onClose={close} />}
      {dialog?.kind === "ipv4" && <Ipv4Modal n={dialog.n} onClose={close} />}
    </>
  );
}
