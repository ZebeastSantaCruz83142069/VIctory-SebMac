#!/usr/bin/env python3
"""Reads what VICTORY_CRASH_TRAIL=1 leaves (crates/victory-gpu/src/crash_trail.rs).

  crash-trail.py FILE                 the crash: registers, and for each page a wrong pointer came from,
                                      what mapped and wrote it
  crash-trail.py FILE at ADDRESS...   the same for addresses given (hex)
  crash-trail.py FILE hazards         writes whose page changed hands on the way, over the whole file

Nothing is sent anywhere; the files hold pieces of the title's memory and stay on this machine.
"""
import bisect
import collections
import struct
import sys

PAGE = 1 << 16
KINDS = {1: 'map', 2: 'unmap', 3: 'gpu-mapping', 4: 'scatter', 5: 'reserve', 6: 'free', 16: 'read', 17: 'read-pages',
         32: 'gpu-write', 33: 'gpu-written', 34: 'gpu-pages', 35: 'back-buffer', 36: 'back-texture', 37: 'back-value',
         38: 'short', 39: 'submit', 40: 'finished'}
Event = collections.namedtuple('Event', 'us thread kind at len extra more')


class Trail:
    def __init__(self, path):
        data = open(path, 'rb').read()
        if data[:8] != b'VTRAIL1\0':
            sys.exit(f'{path}: not a trail')
        self.rings, self.names, self.views, self.memory, self.head = [[], [], [], [], []], [], [], [], ''
        at = 8
        while at + 16 <= len(data):
            name, size = data[at:at + 4].decode(), struct.unpack_from('<Q', data, at + 8)[0]
            body = data[at + 16:at + 16 + size]
            at += 16 + size
            if name == 'HEAD':
                self.head = body.decode(errors='replace')
            elif name.startswith('RIN'):
                self.rings[int(name[3])] = [self.event(w) for w in struct.iter_unpack('<4Q', body)]
            elif name == 'NAME':
                self.names = body.decode(errors='replace').split('\n')
            elif name == 'VIEW':
                self.views = sorted(struct.iter_unpack('<3Q', body))
            elif name == 'MEMO':
                self.memory.append((struct.unpack_from('<Q', body)[0], body[8:]))
        self.values = {}
        for line in self.head.split('\n'):
            key, _, value = line.partition('=')
            if value and ' ' not in key and key not in self.values:
                try:
                    self.values[key] = int(value, 0)
                except ValueError:
                    pass
        self.now = self.values.get('micros', 0)
        # The address areas and the values written back have rings of their own, and what was noted while the
        # file was written is left out.
        self.rings[2] = sorted(self.rings[2] + self.rings.pop(), key=lambda e: e.us)
        self.rings[0] = sorted(self.rings[0] + self.rings.pop(), key=lambda e: e.us)
        self.rings = [[e for e in ring if e.us <= self.now] for ring in self.rings]
        self.starts = [v[0] for v in self.views]

    @staticmethod
    def event(w):
        return Event(w[3] >> 24, w[3] >> 8 & 0xffff, w[3] & 0xff, w[0], w[1] & (1 << 40) - 1, w[1] >> 40, w[2])

    def place(self, at):
        """The physical page shown at `at`, or None."""
        n = bisect.bisect_right(self.starts, at) - 1
        if n >= 0 and at < self.views[n][0] + self.views[n][1]:
            return self.views[n][2] + (at - self.views[n][0]) // PAGE
        return None

    def shown(self, place):
        return [v[0] + (place - v[2]) * PAGE for v in self.views if v[2] <= place < v[2] + v[1] // PAGE]

    def source(self, more):
        n, offset = more >> 48, more & (1 << 48) - 1
        return f'{self.names[n] if n < len(self.names) else n} +{offset:#x}'

    def line(self, e):
        ago = (self.now - e.us) / 1e6
        text = f'  -{ago:9.4f} s  thread {e.thread * 4:#06x}  {KINDS.get(e.kind, e.kind):12} {e.at:#x} +{e.len:#x}'
        if e.kind in (1, 2):
            text += f'  page {e.more:#x}'
        elif e.kind == 3:
            text += f'  from {e.more:#x}, {e.extra} submissions on their way'
        elif e.kind == 5:
            text += f'  kind {e.more & 0xffffffff:#x} flags {e.more >> 32:#x} {"direct" if e.extra & 1 else ""}'
        elif e.kind in (16, 17):
            text += f'  {["begins", "done", "FAILED"][min(e.extra, 2)] if e.kind == 16 else ""} {self.source(e.more)}'
        elif e.kind == 32:
            text += f'  submission {e.more}'
        elif e.kind == 34:
            text += f'  seen after submission {e.more}'
        elif e.kind == 36:
            text += f'  {e.extra >> 12}x{e.extra & 0xfff}'
        elif e.kind == 38:
            text += f'  only {e.more:#x} mapped'
        return text

    def history(self, page):
        """Every event about the 64 KiB of addresses at `page` or the physical page there."""
        now = self.place(page)
        # The pages these addresses showed over the time kept, and since when.
        out = []
        for e in self.rings[0]:
            if e.kind in (1, 2):
                here = e.at <= page < e.at + e.len
                same = now is not None and e.more <= now < e.more + max(e.len // PAGE, 1)
                if here or same:
                    out.append(e)
            elif e.kind == 3 and e.at <= page < e.at + e.len:
                out.append(e)
            elif e.kind in (5, 6) and e.at <= page < e.at + max(e.len, 1):
                out.append(e)
        aliases = set(self.shown(now)) if now is not None else set()
        aliases.add(page)
        for e in self.rings[1]:
            if e.kind == 17:
                if now is not None and e.at <= now < e.at + e.len // PAGE:
                    out.append(e)
            elif any(e.at < a + PAGE and a < e.at + e.len for a in aliases):
                out.append(e)
        for e in self.rings[2]:
            if e.kind in (39, 40):
                continue
            if any(e.at < a + PAGE and a < e.at + e.len for a in aliases):
                out.append(e)
        return now, sorted(aliases), sorted(out, key=lambda e: e.us)

    def tell(self, at, most=60):
        page = at & ~(PAGE - 1)
        place, aliases, events = self.history(page)
        shown = ', '.join(hex(a) for a in aliases)
        print(f'\n{at:#x}: physical page {place if place is None else hex(place)}, shown at {shown}; {len(events)} events')
        for e in events[-most:]:
            print(self.line(e))
        for start, data in self.memory:
            if start <= at < start + len(data) and len(data) >= PAGE:
                k = (at - start) & ~15
                print('  bytes there:')
                for row in range(max(k - 32, 0), min(k + 96, len(data)), 16):
                    print(f'    {start + row:#x}  {data[row:row + 16].hex(" ", 2)}')
                break


def crash(t):
    print(t.head)
    print('events:', ', '.join(f'{len(r)} over {(r[-1].us - r[0].us) / 1e6:.1f} s' if r else '0' for r in t.rings),
          f'; {len(t.views)} views; {len(t.memory)} pieces of memory')
    registers = {k: v for k, v in t.values.items() if k not in ('unix_ms', 'micros')}
    wild = {v: k for k, v in registers.items() if v >> 48 not in (0, 0xffff)}
    found = {}
    for start, data in t.memory:
        for value, name in wild.items():
            k = data.find(struct.pack('<Q', value))
            while k >= 0:
                if (start + k) % 8 == 0:
                    found[start + k] = f'{name} = {value:#x}'
                k = data.find(struct.pack('<Q', value), k + 1)
    for at, what in sorted(found.items()):
        print(f'\n{what} was read from here:')
        t.tell(at)
    if not found:
        print('\nno register holds a wrong pointer found in memory: the pages the registers name')
        for name, value in registers.items():
            if t.place(value) is not None:
                print(f'\n{name}')
                t.tell(value, 20)


def hazards(t):
    """Writes that began while their addresses showed one page and ended (or may have) after they showed another."""
    changes = collections.defaultdict(list)
    for e in t.rings[0]:
        if e.kind == 1:
            for k in range(e.len // PAGE):
                changes[e.at + k * PAGE].append((e.us, e.more + k, e.thread))
        elif e.kind == 2:
            for k in range(e.len // PAGE):
                changes[e.at + k * PAGE].append((e.us, None, e.thread))

    def moved(at, size, since, until):
        """Pages of the range that changed hands between the two times."""
        out = []
        for page in range(at & ~(PAGE - 1), at + size, PAGE):
            for us, place, thread in changes.get(page, ()):
                if since < us < until and place is not None:
                    before = [p for u, p, _ in changes[page] if u <= since and p is not None]
                    if before and before[-1] != place:
                        out.append((page, us, before[-1], place))
        return out

    span = [r[-1].us - r[0].us if r else 0 for r in t.rings]
    print(f'{len(t.rings[0])} mappings over {span[0] / 1e6:.1f} s, {len(t.rings[1])} reads over {span[1] / 1e6:.1f} s, '
          f'{len(t.rings[2])} writes over {span[2] / 1e6:.1f} s')
    print('by kind:', dict(collections.Counter(KINDS.get(e.kind, e.kind) for r in t.rings for e in r).most_common()))

    # Storage reads to addresses, from their start to their end.
    begun, reads = {}, 0
    for e in t.rings[1]:
        if e.kind != 16:
            continue
        if e.extra == 0:
            begun[e.thread] = e
        elif e.thread in begun:
            b = begun.pop(e.thread)
            for page, us, old, new in moved(b.at, b.len, b.us, e.us):
                reads += 1
                if reads <= 20:
                    print(f'read under way when its page changed: {page:#x} {old:#x} -> {new:#x}, {(us - b.us) / 1e3:.2f} ms in\n{t.line(b)}')
    print(f'storage reads whose page changed hands on the way: {reads}')

    # GPU writes, from their submission until it is known to have run.
    finished = [(e.at, e.us) for e in t.rings[2] if e.kind == 40]
    tokens = [f[0] for f in finished]
    late = collections.Counter()
    for e in t.rings[2]:
        if e.kind == 32:
            n = bisect.bisect_left(tokens, e.more)
            until = finished[n][1] if n < len(finished) else t.now
            for page, us, old, new in moved(e.at, e.len, e.us, until):
                late['copies'] += 1
                if late['copies'] <= 20:
                    print(f'GPU copy or fill under way when its page changed: {page:#x} {old:#x} -> {new:#x}\n{t.line(e)}')
    # Pages shaders wrote: the write happened between the finish before the one seen and now.
    seen = [e for e in t.rings[2] if e.kind == 34]
    submitted = {e.at: e.us for e in t.rings[2] if e.kind == 39}
    for e in seen:
        n = bisect.bisect_left(tokens, e.more)
        # The oldest submission that may still have been running at the look before.
        oldest = tokens[max(n - 40, 0)] if tokens else 0
        since = submitted.get(oldest, e.us - 200_000)
        for page, us, old, new in moved(e.at, e.len, max(since, e.us - 200_000), e.us):
            late['shaders'] += 1
            if late['shaders'] <= 20:
                print(f'shader write seen {(e.us - us) / 1e3:.2f} ms after its page changed: {page:#x} {old:#x} -> {new:#x}\n{t.line(e)}')
    print(f'GPU writes whose page changed hands on the way: {dict(late)}')

    shorts = [e for e in t.rings[2] if e.kind == 38]
    writes = {(e.at, e.len) for e in t.rings[2] if e.kind == 32}
    bad = [e for e in shorts if (e.at, e.len) in writes]
    print(f'ranges past their mapped memory: {len(shorts)}, of them written: {len(bad)}')
    for e in (bad or shorts)[:20]:
        print(t.line(e))

    # One physical page shown at two addresses at once, with a write through one.
    twice = collections.Counter()
    for at, size, place in t.views:
        for k in range(size // PAGE):
            twice[place + k] += 1
    print('physical pages by the addresses that show them:', dict(sorted(collections.Counter(twice.values()).items())[:8]))
    flight = [e.extra for e in t.rings[0] if e.kind == 3]
    if flight:
        flight.sort()
        busy = sum(f > 0 for f in flight)
        print(f'GPU mapping copies: {len(flight)}, {busy} with submissions on their way (median {flight[len(flight) // 2]}, most {flight[-1]})')


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    t = Trail(sys.argv[1])
    if len(sys.argv) == 2:
        crash(t)
    elif sys.argv[2] == 'at':
        for a in sys.argv[3:]:
            t.tell(int(a, 16))
    elif sys.argv[2] == 'hazards':
        hazards(t)
    else:
        sys.exit(__doc__)


main()
