/*
  Pyro Studio UI kit. Import everything from '@/ui'.
  The kit knows nothing about tickets, workspaces or the store: components take plain props.
  Theme tokens live in src/index.css.
*/
import { installFocusVisible } from './focus';

// Keyboard focus rings need this in Pyro (see focus.ts). Safe to call more than once.
installFocusVisible();

// Utilities
export { cn } from './cn';
export { useHotkey, useOutsideClick, useControllable, useLatest, hotkeyLabel, isMac } from './hooks';
export { installFocusVisible, lastInputWasKeyboard } from './focus';
export { useAnchoredPosition } from './position';
export type { Placement, Anchor, Side } from './position';
export type { IconLike } from './icon';
export type { Size, Tone } from './styles';

// Basics
export { Button } from './Button';
export type { ButtonProps, ButtonVariant } from './Button';
export { IconButton } from './IconButton';
export type { IconButtonProps } from './IconButton';
export { Link } from './Link';
export type { LinkProps } from './Link';
export { Kbd } from './Kbd';
export type { KbdProps } from './Kbd';
export { Spinner } from './Spinner';
export type { SpinnerProps } from './Spinner';
export { Progress } from './Progress';
export type { ProgressProps } from './Progress';
export { Skeleton } from './Skeleton';
export type { SkeletonProps } from './Skeleton';

// Identity and status
export { Logo } from './Logo';
export type { LogoProps } from './Logo';
export { Avatar, AvatarStack, AVATAR_COLORS, avatarColor, initials } from './Avatar';
export type { AvatarProps, AvatarStackProps, AvatarSize } from './Avatar';
export { Badge } from './Badge';
export type { BadgeProps } from './Badge';
export { StatusDot } from './StatusDot';
export type { StatusDotProps } from './StatusDot';
export { Pill } from './Pill';
export type { PillProps } from './Pill';
export { Tag } from './Tag';
export type { TagProps } from './Tag';

// Inputs
export { Field, useFieldControl } from './Field';
export type { FieldProps } from './Field';
export { Input } from './Input';
export type { InputProps } from './Input';
export { Textarea } from './Textarea';
export type { TextareaProps } from './Textarea';
export { SearchInput } from './SearchInput';
export type { SearchInputProps } from './SearchInput';
export { NumberField } from './NumberField';
export type { NumberFieldProps } from './NumberField';
export { Checkbox } from './Checkbox';
export type { CheckboxProps } from './Checkbox';
export { Switch } from './Switch';
export type { SwitchProps } from './Switch';
export { Slider } from './Slider';
export type { SliderProps } from './Slider';
export { Select } from './Select';
export type { SelectProps, SelectOption } from './Select';
export { Combobox } from './Combobox';
export type { ComboboxProps, ComboboxOption } from './Combobox';
export { ColorField, DEFAULT_SWATCHES, normalizeHex, hexToHsv, hsvToHex } from './ColorField';
export type { ColorFieldProps } from './ColorField';

// Navigation and grouping
export { Tabs, TabPanel } from './Tabs';
export type { TabsProps, TabItem, TabPanelProps } from './Tabs';
export { Segmented } from './Segmented';
export type { SegmentedProps, SegmentedOption } from './Segmented';
export { Menu, MenuPanel, ContextMenu } from './Menu';
export type { MenuProps, MenuItem, ContextMenuProps } from './Menu';
export { Tree } from './Tree';
export type { TreeProps, TreeNode } from './Tree';
export { ListRow } from './ListRow';
export type { ListRowProps } from './ListRow';

// Overlays
export { Popover, FloatingPanel } from './Popover';
export type { PopoverProps, FloatingPanelProps } from './Popover';
export { Tooltip } from './Tooltip';
export type { TooltipProps } from './Tooltip';
export { Dialog } from './Dialog';
export type { DialogProps } from './Dialog';
export { Drawer } from './Drawer';
export type { DrawerProps } from './Drawer';
export { DOCKED_ATTR, toast, Toaster } from './Toasts';
export type { ToastOptions, ToastTone, ToasterProps } from './Toasts';
export { confirm, ConfirmDialog } from './ConfirmDialog';
export type { ConfirmOptions, ConfirmDialogProps } from './ConfirmDialog';
export { Portal } from './Portal';

// Layout
export { Panel, PanelHeader } from './Panel';
export type { PanelProps, PanelHeaderProps } from './Panel';
export { SplitPane } from './SplitPane';
export type { SplitPaneProps } from './SplitPane';
export { Toolbar, ToolbarSpacer } from './Toolbar';
export type { ToolbarProps } from './Toolbar';
export { Divider } from './Divider';
export type { DividerProps } from './Divider';
export { ScrollArea } from './ScrollArea';
export type { ScrollAreaProps } from './ScrollArea';
export { EmptyState } from './EmptyState';
export type { EmptyStateProps } from './EmptyState';
export { Banner } from './Banner';
export type { BannerProps, BannerTone } from './Banner';
export { Card } from './Card';
export type { CardProps } from './Card';
export { Stat } from './Stat';
export type { StatProps } from './Stat';
export { SectionTitle } from './SectionTitle';
export type { SectionTitleProps } from './SectionTitle';

// Data
export { Table } from './Table';
export type { TableProps, TableColumn } from './Table';
export { KeyValue } from './KeyValue';
export type { KeyValueProps, KeyValueItem } from './KeyValue';
export { CodeBlock, copyText } from './CodeBlock';
export type { CodeBlockProps } from './CodeBlock';
export { DiffView } from './DiffView';
export type { DiffViewProps, DiffFile, DiffHunk } from './DiffView';
export { Steps } from './Steps';
export type { StepsProps, Step, StepStatus } from './Steps';
