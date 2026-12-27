import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { Button } from "./components/ui/button";

export const tabs = ["Changes", "Review", "ADRs"] as const;
export type InspectorTab = (typeof tabs)[number];

export type Inspection = {
  error?: string;
  scope: string;
  files: { path: string; status: string }[];
  findings: { id: string; title: string; body: string; mark: string; file?: string; line?: number }[];
  decisions: { title: string; status: string }[];
};

const empty = {
  Changes: "No changes in this comparison.",
  Review: "No findings for this comparison. Run a review in bb to see results here.",
  ADRs: "No matching decisions.",
};

type Props = {
  path: string;
  file: string;
  tab: InspectorTab;
  data: Inspection | null;
  onTab: (tab: InspectorTab) => void;
  onFile: (file: string) => void;
  onDecide: () => void;
  onError: (message: string) => void;
};

export function Inspector({ path, file, tab, data, onTab, onFile, onDecide, onError }: Props) {
  const [deciding, setDeciding] = useState(false);

  async function decide(id: string, mark: string) {
    if (!data || deciding) return;
    setDeciding(true);
    try {
      await invoke("decide", { path, scope: data.scope, id, mark });
      onDecide();
    } catch (error) {
      onError(String(error));
    } finally {
      setDeciding(false);
    }
  }

  return (
    <article>
      <header data-tauri-drag-region>Inspector</header>
      <nav aria-label="Inspector">
        {tabs.map((name) => (
          <Button
            key={name}
            className={tab === name ? "active" : ""}
            aria-pressed={tab === name}
            onClick={() => onTab(name)}
          >
            {name}
          </Button>
        ))}
      </nav>
      <section id="items">
        {!data && <p>Loading…</p>}
        {data?.error && <p>{data.error}</p>}
        {data &&
          tab === "Changes" &&
          (data.files.length
            ? data.files.map((entry) => (
                <Button
                  key={entry.path}
                  className={file === entry.path ? "file active" : "file"}
                  title={entry.path}
                  onClick={() => onFile(entry.path)}
                >
                  <small>{entry.status}</small>
                  <span className="cut">{entry.path}</span>
                </Button>
              ))
            : !data.error && <p>{empty.Changes}</p>)}
        {data &&
          tab === "Review" &&
          (data.findings.length
            ? data.findings.map((finding) => {
                const file = finding.file;
                return (
                  <div className="card" key={finding.id}>
                    <small>{finding.mark}</small>
                    <strong>{finding.title}</strong>
                    <p>{finding.body}</p>
                    {file && (
                      <Button onClick={() => onFile(file)}>
                        {file}
                        {finding.line ? ` · ${finding.line}` : ""}
                      </Button>
                    )}
                    <footer>
                      {(
                        [
                          ["Queue", "queued"],
                          ["Dismiss", "dismissed"],
                          ["Clear", "clear"],
                        ] as const
                      ).map(
                        ([label, mark]) =>
                          mark !== finding.mark && (
                            <Button key={mark} disabled={deciding} onClick={() => void decide(finding.id, mark)}>
                              {label}
                            </Button>
                          ),
                      )}
                    </footer>
                  </div>
                );
              })
            : !data.error && <p>{empty.Review}</p>)}
        {data &&
          tab === "ADRs" &&
          (data.decisions.length
            ? data.decisions.map((decision) => (
                <div className="card" key={decision.title}>
                  <small>{decision.status}</small>
                  {decision.title}
                </div>
              ))
            : !data.error && <p>{empty.ADRs}</p>)}
      </section>
    </article>
  );
}
