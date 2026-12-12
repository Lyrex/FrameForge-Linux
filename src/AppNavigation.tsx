export type Module = "inventory" | "foundry" | "market" | "relics" | "rivens" | "timers" | "arbitrations" | "statistics" | "mastery" | "companions";

const MODULE_NAV = "w-18 shrink-0 bg-surface border-r border-border flex flex-col items-center py-2 gap-1";
const MODULE_BTN =
  "flex flex-col items-center gap-1 w-17 px-1 py-2 bg-transparent border-0 rounded-8 text-muted cursor-pointer transition-[background,color] duration-100 overflow-hidden";
const MODULE_BTN_ON = "text-accent! bg-accent/12!";
const MODULE_BTN_OFF = "text-muted hover:bg-white/6 hover:text-foreground";
const MODULE_LABEL = "text-9 font-semibold tracking-normal w-full text-center line-clamp-2 break-all leading-1.3";

interface AppNavigationProps {
  activeModule: Module;
  onModuleChange: (module: Module) => void;
}

const MODULES: { id: Module; icon: string; label: string; title: string }[] = [
  { id: "inventory", icon: "/inventory-icon.png", label: "Inventory", title: "Inventory" },
  { id: "foundry", icon: "/foundry-icon.png", label: "Foundry", title: "Foundry" },
  { id: "market", icon: "/market-icon.png", label: "Market", title: "Market Helper" },
  { id: "relics", icon: "/relic-icon.png", label: "Relics", title: "Relic Helper" },
  { id: "timers", icon: "/timers-icon.png", label: "Timers", title: "Timers" },
  { id: "arbitrations", icon: "/arbitrations-icon.png", label: "Arbitrations", title: "Arbitrations" },
  { id: "statistics", icon: "/statistics-icon.png", label: "Statistics", title: "Statistics" },
  { id: "rivens", icon: "/riven-icon.png", label: "Rivens", title: "Riven Analyzer" },
  { id: "mastery", icon: "/completionist-icon.png", label: "Mastery", title: "Mastery" },
  { id: "companions", icon: "/companions-icon.svg", label: "Companions", title: "Companions" },
];

export default function AppNavigation({ activeModule, onModuleChange }: AppNavigationProps) {
  return (
    <nav className={MODULE_NAV} aria-label="Modules">
      {MODULES.map(({ id, icon, label, title }) => (
        <button key={id} className={`${MODULE_BTN} ${activeModule === id ? MODULE_BTN_ON : MODULE_BTN_OFF}`}
          aria-current={activeModule === id ? "page" : undefined} onClick={() => onModuleChange(id)} title={title}>
          <img src={icon} alt="" className="size-6 object-contain" />
          <span className={MODULE_LABEL}>{label}</span>
        </button>
      ))}
    </nav>
  );
}
