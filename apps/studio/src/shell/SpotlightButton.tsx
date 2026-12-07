/** The button that opens Cmd K. The top bar and the projects home both carry it. */
import { Search } from 'lucide-react';
import { Button, Kbd } from '@/ui';
import { shell } from './api';

export function SpotlightButton({ compact }: { /** In a crowded bar: the icon alone below 1340px, the word from 1700px. */ compact?: boolean }) {
  if (!compact) {
    return (
      <Button icon={Search} aria-label="Search and ask" title="Search and ask (Cmd K)" onClick={() => shell.openSpotlight()} className="font-normal text-muted">
        <Kbd keys="mod+k" />
      </Button>
    );
  }
  return (
    <Button icon={Search} aria-label="Search and ask" title="Search and ask (Cmd K)" onClick={() => shell.openSpotlight()} className="justify-start font-normal text-muted max-[1339px]:w-7 max-[1339px]:justify-center max-[1339px]:px-0 min-[1700px]:w-36">
      <span className="hidden flex-1 text-left min-[1700px]:inline">Search</span>
      <Kbd keys="mod+k" className="max-[1339px]:hidden" />
    </Button>
  );
}
