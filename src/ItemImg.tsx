import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { cdnUrl, useImgLadder } from "./ImgCacheDir";


function BlueprintIcon() {
  return (
    <svg className="img-fallback size-8 shrink-0 rounded-4 border-0 bg-transparent p-0" viewBox="0 0 32 32" fill="none" xmlns="http://www.w3.org/2000/svg">
      <rect x="5" y="2" width="17" height="22" rx="1.5" fill="#0d1f33" strokeWidth="1.2" style={{ stroke: "var(--color-accent)" }}/>
      <path d="M18 2 L22 6 L18 6 Z" opacity="0.5" style={{ fill: "var(--color-accent)" }}/>
      <line x1="8" y1="11" x2="19" y2="11" strokeWidth="1" opacity="0.9" style={{ stroke: "var(--color-accent)" }}/>
      <line x1="8" y1="14" x2="19" y2="14" strokeWidth="1" opacity="0.9" style={{ stroke: "var(--color-accent)" }}/>
      <line x1="8" y1="17" x2="14" y2="17" strokeWidth="1" opacity="0.9" style={{ stroke: "var(--color-accent)" }}/>
      <circle cx="23" cy="23" r="6" strokeWidth="1.2" style={{ fill: "var(--color-background)", stroke: "var(--color-accent)" }}/>
      <line x1="23" y1="20" x2="23" y2="26" strokeWidth="1.2" style={{ stroke: "var(--color-accent)" }}/>
      <line x1="20" y1="23" x2="26" y2="23" strokeWidth="1.2" style={{ stroke: "var(--color-accent)" }}/>
    </svg>
  );
}

interface Props {
  imageName?: string | (string | undefined)[];
  category?: string;
  size?: number;
  className?: string;
  style?: CSSProperties;
  fallbackClassName?: string;
  fallbackText?: string;
  /** Rendered in place of the letter tile when there is no image. */
  fallback?: ReactNode;
}

const toUrl = (n?: string) => n?.startsWith("http") || n?.startsWith("/") ? n : cdnUrl(n);

const IMG = "shrink-0 rounded-4 object-contain transition-[opacity,translate,scale] duration-250 ease-out";
const IMG_PENDING = "opacity-0 -translate-x-1 -translate-y-1 scale-90";
const FALLBACK = "img-fallback flex shrink-0 items-center justify-center rounded-4 border border-border bg-white/6 font-semibold text-muted";

export default function ItemImg({ imageName, category = "?", size, className = "img", style, fallbackClassName, fallbackText, fallback }: Props) {
  const { src, key, onError } = useImgLadder((Array.isArray(imageName) ? imageName : [imageName]).map(toUrl));
  const [loaded, setLoaded] = useState(false);
  const ref = useRef<HTMLImageElement>(null);
  // The default "img" look is a 32px tile; callers passing their own class size the image themselves.
  const defaultLook = className === "img";
  const px = size ?? (defaultLook ? 32 : undefined);
  const box = px === undefined ? style : { width: px, height: px, flexShrink: 0 as const, ...style };

  useEffect(() => {
    setLoaded(Boolean(ref.current?.complete));
  }, [src]);

  if (!src) {
    if (fallback !== undefined) return <>{fallback}</>;
    if (category === "Blueprints") return <BlueprintIcon />;
    return <span className={fallbackClassName ?? FALLBACK} style={{ ...box, fontSize: px && px * 0.35 }}>{fallbackText ?? category[0].toUpperCase()}</span>;
  }
  const imgClass = defaultLook ? `img ${IMG}${loaded ? "" : ` ${IMG_PENDING}`}` : className;
  return (
    <img key={key} ref={ref} className={imgClass} style={box} src={src} alt="" loading="lazy"
      onError={onError} onLoad={() => setLoaded(true)} />
  );
}
