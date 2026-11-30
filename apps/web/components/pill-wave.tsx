import { AudioVisualizer } from "./audio-visualizer";

/** Heights in pixels of the seven placeholder bars the website's microphone pills animate. */
const WAVE_HEIGHTS = [4, 8, 11, 7, 10, 5, 8];

interface PillWaveProps {
  stream: MediaStream | null;
  /** Pixels: the width of each placeholder bar, and of the gap between two. */
  barWidth: 2 | 3;
  /** Pixels: the height of the live wave. */
  height: number;
  className: string;
  /** Set when the live wave, but not the bars, needs a box of its own. */
  liveWrapperClassName?: string;
}

/** A microphone pill's wave: the live sound of its stream, or placeholder bars without one. */
export function PillWave({ stream, barWidth, height, className, liveWrapperClassName }: PillWaveProps) {
  if (stream) {
    const liveWave = <AudioVisualizer audio={stream} height={height} className={className} />;
    return liveWrapperClassName ? <div className={liveWrapperClassName}>{liveWave}</div> : liveWave;
  }
  const [gapClass, widthClass] = barWidth === 2 ? ["gap-[2px]", "w-[2px]"] : ["gap-[3px]", "w-[3px]"];
  return (
    <div className={`flex items-center ${gapClass}`}>
      {WAVE_HEIGHTS.map((h, i) => (
        <div
          key={i}
          className={`${widthClass} rounded-full bg-black/70 animate-wave-bar`}
          style={{ height: `${h}px`, animationDelay: `${i * 0.09}s` }}
        />
      ))}
    </div>
  );
}
