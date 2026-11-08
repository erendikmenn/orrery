import { type ThemeChoice, chooseTheme, useThemeChoice } from "./theme.ts";

const CHOICES: { value: ThemeChoice; label: string }[] = [
  { value: "system", label: "System" },
  { value: "paper", label: "Paper" },
  { value: "night", label: "Night" },
];

export function ThemeControl() {
  const choice = useThemeChoice();
  return (
    <fieldset>
      <legend className="mb-1 text-label text-muted">Theme</legend>
      <div className="flex flex-wrap gap-1">
        {CHOICES.map(({ value, label }) => (
          <button
            key={value}
            type="button"
            aria-pressed={choice === value}
            onClick={() => chooseTheme(value)}
            className="min-h-11 rounded-md px-3 text-muted hover:bg-hover aria-pressed:bg-sel aria-pressed:font-medium aria-pressed:text-ink aria-pressed:underline"
          >
            {label}
          </button>
        ))}
      </div>
    </fieldset>
  );
}
