import { useState } from "react";
import { SecondaryButton } from "../shared/ui/ActionButton";
import { ROW_CLASS, ROW_INFO_CLASS, ROW_LABEL_CLASS, ROW_DESC_CLASS, SECTION_MSG_CLASS } from "../shared/settingsStyles";
import { checkForUpdate, type UpdateAvailable } from "./updater";
import { checkMessage, runCheck } from "./updateFlow";

interface Props {
  onUpdateFound: (update: UpdateAvailable) => void;
}

export default function UpdateCheckRow({ onUpdateFound }: Props) {
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");

  async function run() {
    setBusy(true);
    setMsg("");
    const result = await runCheck(checkForUpdate);
    setBusy(false);
    setMsg(checkMessage(result));
    if (result.kind === "available") onUpdateFound(result.update);
  }

  return (
    <>
      <div className={ROW_CLASS}>
        <div className={ROW_INFO_CLASS}>
          <span className={ROW_LABEL_CLASS}>Updates</span>
          <span className={ROW_DESC_CLASS}>
            Nothing is downloaded or installed until you confirm it.
          </span>
        </div>
        <SecondaryButton onClick={run} disabled={busy}>
          {busy ? "Checking…" : "Check for updates"}
        </SecondaryButton>
      </div>
      {msg && <div className={SECTION_MSG_CLASS}>{msg}</div>}
    </>
  );
}
