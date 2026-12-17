// Adapted from shadcn/ui's New York Select and Dropdown Menu (see LICENSE-shadcn.md).
import * as SelectPrimitive from '@radix-ui/react-select';
import * as Menu from '@radix-ui/react-dropdown-menu';
import { Check, ChevronDown, ChevronUp } from 'lucide-react';
import { animate } from 'motion/mini';
import {
  Children,
  isValidElement,
  type ComponentProps,
  type ReactElement,
  type ReactNode,
} from 'react';
import { cn } from '../lib/cn';

const trigger =
  'group inline-flex min-h-8 min-w-0 max-w-full items-center justify-between gap-2 rounded-lg border border-slate-300 bg-panel px-2.5 py-1.5 text-left text-sm text-panel-text shadow-xs outline-none transition-colors hover:border-slate-400 focus-visible:border-action-text focus-visible:ring-2 focus-visible:ring-action-text/25 disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-red-500 data-[state=open]:border-action-text dark:border-slate-700 dark:hover:border-slate-500 dark:data-[state=open]:border-action-text';
const content =
  'z-[60] max-w-[min(32rem,calc(100vw-1rem))] overflow-hidden rounded-lg border border-divider bg-panel text-panel-text shadow-lg';
const item =
  'relative flex min-h-8 cursor-pointer select-none items-center rounded-md py-1.5 pl-2 pr-8 text-sm outline-none [overflow-wrap:anywhere] data-[state=checked]:font-medium data-[state=checked]:text-action-text data-[highlighted]:bg-blue-50 dark:data-[highlighted]:bg-blue-950 data-[disabled]:pointer-events-none data-[disabled]:opacity-50';
const chevron =
  'size-4 shrink-0 text-muted-text motion-safe:transition-transform motion-safe:duration-150 group-data-[state=open]:rotate-180';
const check = 'absolute right-2 top-1/2 size-4 -translate-y-1/2 text-action-text';

function animateMenu(node: HTMLDivElement | null) {
  if (!node?.animate || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  const animation = animate(
    [node],
    { opacity: [0, 1], transform: ['scale(0.98)', 'scale(1)'] },
    { duration: 0.14, ease: 'easeOut' },
  );
  return () => animation.cancel();
}

type TriggerProps = Pick<
  ComponentProps<'button'>,
  | 'id'
  | 'className'
  | 'disabled'
  | 'aria-label'
  | 'aria-labelledby'
  | 'aria-invalid'
  | 'aria-describedby'
>;
type Value = string | number;

export function Select({
  value,
  onValueChange,
  children,
  className,
  disabled,
  required,
  ...props
}: TriggerProps & {
  required?: boolean;
  value: Value;
  onValueChange: (value: string) => void;
  children: ReactNode;
}) {
  // Empty strings are real filter choices and must stay empty for required forms.
  const options = Children.toArray(children);
  const selected = findOption(children, value);
  const label = selected
    ? selected.props.children
    : value || (options.length ? 'Select…' : 'No options');
  return (
    <SelectPrimitive.Root
      required={required}
      disabled={disabled || !options.length}
      value={String(value)}
      onValueChange={onValueChange}
    >
      <SelectPrimitive.Trigger
        {...props}
        data-slot="select-trigger"
        className={cn(trigger, className)}
      >
        <span className="truncate">
          <SelectPrimitive.Value data-slot="select-value" placeholder={label}>
            {label}
          </SelectPrimitive.Value>
        </span>
        <SelectPrimitive.Icon asChild>
          <ChevronDown className={chevron} />
        </SelectPrimitive.Icon>
      </SelectPrimitive.Trigger>
      <SelectPrimitive.Portal>
        <SelectPrimitive.Content
          ref={animateMenu}
          data-slot="select-content"
          position="popper"
          align="start"
          sideOffset={4}
          collisionPadding={8}
          className={cn(
            content,
            'max-h-[min(22rem,var(--radix-select-content-available-height))] min-w-(--radix-select-trigger-width) origin-(--radix-select-content-transform-origin)',
          )}
        >
          <SelectPrimitive.ScrollUpButton className="flex justify-center py-1">
            <ChevronUp className="size-4" />
          </SelectPrimitive.ScrollUpButton>
          <SelectPrimitive.Viewport className="p-1">{children}</SelectPrimitive.Viewport>
          <SelectPrimitive.ScrollDownButton className="flex justify-center py-1">
            <ChevronDown className="size-4" />
          </SelectPrimitive.ScrollDownButton>
        </SelectPrimitive.Content>
      </SelectPrimitive.Portal>
    </SelectPrimitive.Root>
  );
}

interface Selection {
  value: Value;
  children: ReactNode;
  disabled?: boolean;
}

/** The item for `value`, looking inside `SelectGroup`s too. */
function findOption(children: ReactNode, value: Value): ReactElement<Selection> | undefined {
  for (const child of Children.toArray(children)) {
    if (!isValidElement<{ children?: ReactNode } & Partial<Selection>>(child)) continue;
    if (child.type === SelectGroup) {
      const found = findOption(child.props.children, value);
      if (found) return found;
    } else if (child.props.value !== undefined && String(child.props.value) === String(value)) {
      return child as ReactElement<Selection>;
    }
  }
  return undefined;
}

/** A labelled group of `SelectItem`s, like a native `<optgroup>`. */
export function SelectGroup({ label, children }: { label: string; children: ReactNode }) {
  return (
    <SelectPrimitive.Group>
      <SelectPrimitive.Label className="px-2 pb-1 pt-2 text-xs font-medium text-muted-text">
        {label}
      </SelectPrimitive.Label>
      {children}
    </SelectPrimitive.Group>
  );
}

export function SelectItem({ value, children, disabled }: Selection) {
  return (
    <SelectPrimitive.Item
      data-slot="select-item"
      value={String(value)}
      disabled={disabled}
      className={item}
    >
      <SelectPrimitive.ItemText>{children}</SelectPrimitive.ItemText>
      <SelectPrimitive.ItemIndicator>
        <Check className={check} />
      </SelectPrimitive.ItemIndicator>
    </SelectPrimitive.Item>
  );
}

export function MultiSelect({
  value,
  options,
  onValueChange,
  placeholder,
  className,
  disabled,
  ...props
}: TriggerProps & {
  value: string[];
  options: string[];
  onValueChange: (value: string[]) => void;
  placeholder: string;
}) {
  return (
    <Menu.Root>
      <Menu.Trigger
        {...props}
        disabled={disabled || !options.length}
        className={cn(trigger, className)}
      >
        <span className="truncate">{value.length ? value.join(', ') : placeholder}</span>
        {value.length > 1 && (
          <span className="ml-auto rounded bg-row-hover px-1 text-xs text-action-text">
            {value.length}
          </span>
        )}
        <ChevronDown aria-hidden className={chevron} />
      </Menu.Trigger>
      <Menu.Portal>
        <Menu.Content
          ref={animateMenu}
          align="start"
          collisionPadding={8}
          sideOffset={4}
          className={cn(
            content,
            'max-h-[min(22rem,var(--radix-dropdown-menu-content-available-height))] min-w-(--radix-dropdown-menu-trigger-width) origin-(--radix-dropdown-menu-content-transform-origin) overflow-y-auto p-1',
          )}
        >
          {options.map((option) => (
            <Menu.CheckboxItem
              key={option}
              className={item}
              checked={value.includes(option)}
              onSelect={(event) => event.preventDefault()}
              onCheckedChange={(checked) =>
                onValueChange(
                  options.filter((key) => (key === option ? checked : value.includes(key))),
                )
              }
            >
              {option}
              <Menu.ItemIndicator>
                <Check className={check} />
              </Menu.ItemIndicator>
            </Menu.CheckboxItem>
          ))}
        </Menu.Content>
      </Menu.Portal>
    </Menu.Root>
  );
}
