const labels: Record<string, string> = {
  web_search: 'Web search',
  google_search: 'Google Search',
  url_context: 'URL context',
  code_execution: 'Code execution',
};

export function NativeToolsPicker({
  options,
  selected,
  onChange,
}: {
  options: readonly string[];
  selected: readonly string[];
  onChange: (tools: string[]) => void;
}) {
  if (!options.length) return null;
  return (
    <fieldset className="space-y-1">
      <legend className="text-xs font-medium text-slate-600 dark:text-slate-300">Native tools</legend>
      <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs">
        {options.map((name) => (
          <label key={name} className="inline-flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={selected.includes(name)}
              onChange={(event) =>
                onChange(event.target.checked ? [...selected, name] : selected.filter((item) => item !== name))
              }
            />
            {labels[name] || name}
          </label>
        ))}
      </div>
    </fieldset>
  );
}
