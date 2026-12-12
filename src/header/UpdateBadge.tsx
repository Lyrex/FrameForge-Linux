const UPDATE_BADGE =
  "inline-flex cursor-pointer items-center gap-1 text-10 font-bold text-success bg-success/15 border border-success/40 rounded-4 px-1.75 py-0.5 shrink-0 tracking-0.02 select-none whitespace-nowrap hover:bg-success/25";

interface UpdateBadgeProps {
  version: string;
  onOpen: () => void;
}

export default function UpdateBadge({ version, onOpen }: UpdateBadgeProps) {
  return (
    <button type="button" className={UPDATE_BADGE} title={`v${version} available — click to install`} onClick={onOpen}>⬆ v{version}</button>
  );
}
