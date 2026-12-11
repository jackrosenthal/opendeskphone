import { Badge, Card, Empty, PageHeader } from "../components/ui";
import type { FxsLineStatus } from "../gen/opendeskphone/v1/status_pb";
import { useStatus } from "../lib/status";
import { SettingsCard, toneSet, type Item } from "./Settings";

const region: Item[] = [
  {
    id: "region.line_country",
    label: "Country",
    type: "choice",
    hint: "The line impedance and ring.",
  },
  {
    id: "region.caller_id_standard",
    label: "Caller ID",
    type: "choice",
    options: [
      ["CALLER_ID_STANDARD_UNSPECIFIED", "Country default"],
      ["CALLER_ID_STANDARD_BELL_202", "Bell 202"],
      ["CALLER_ID_STANDARD_ETSI_FSK", "ETSI FSK"],
      ["CALLER_ID_STANDARD_ETSI_DTMF", "ETSI DTMF"],
    ],
  },
  toneSet,
];

const features = (n: number): Item[] => [
  { id: `lines.${n}.caller_id`, label: "Caller ID", type: "bool" },
  { id: `lines.${n}.call_waiting`, label: "Call waiting", type: "bool" },
  { id: `lines.${n}.call_waiting_caller_id`, label: "Caller ID on call waiting", type: "bool" },
  { id: `lines.${n}.hold`, label: "Hold", type: "bool" },
  { id: `lines.${n}.transfer`, label: "Transfer", type: "bool" },
  { id: `lines.${n}.three_way`, label: "Three-way calling", type: "bool" },
];

export function LineBadge({ line }: { line: FxsLineStatus }) {
  if (line.ringing) return <Badge tone="blue">Ringing</Badge>;
  if (line.remote) return <Badge tone="green">In a call</Badge>;
  if (line.offHook) return <Badge tone="amber">Off hook</Badge>;
  return <Badge>On hook</Badge>;
}

/// The telephone ports of an ATA.
export function Lines() {
  const { status } = useStatus();
  const count = status?.system?.fxsLines ?? 0;
  const lines = status?.fxsLines ?? [];
  return (
    <>
      <PageHeader title="Lines" />
      <div className="grid items-start gap-5 lg:grid-cols-2">
        <Card title="Status">
          {lines.length === 0 ? (
            <Empty>No lines</Empty>
          ) : (
            <ul className="divide-y divide-slate-100 dark:divide-slate-800">
              {lines.map((l) => (
                <li
                  key={l.index}
                  className="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0"
                >
                  <div className="min-w-0">
                    <p className="text-sm font-medium">Line {l.index + 1}</p>
                    {l.remote && (
                      <p className="truncate text-xs text-slate-500 dark:text-slate-400">
                        {l.remote}
                      </p>
                    )}
                  </div>
                  <LineBadge line={l} />
                </li>
              ))}
            </ul>
          )}
        </Card>
        <SettingsCard title="Region" items={region} />
        {Array.from({ length: count }, (_, i) => (
          <SettingsCard key={i} title={`Line ${i + 1}`} items={features(i + 1)} />
        ))}
      </div>
    </>
  );
}
