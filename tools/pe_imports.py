import struct, sys

def imports(path):
    d = open(path, 'rb').read()
    e_lfanew = struct.unpack_from('<I', d, 0x3C)[0]
    assert d[e_lfanew:e_lfanew+4] == b'PE\0\0'
    coff = e_lfanew + 4
    num_sec, = struct.unpack_from('<H', d, coff + 2)
    opt_size, = struct.unpack_from('<H', d, coff + 16)
    opt = coff + 20
    magic, = struct.unpack_from('<H', d, opt)
    dd = opt + (112 if magic == 0x20b else 96)
    imp_rva, = struct.unpack_from('<I', d, dd + 8)
    secs = []
    sec = opt + opt_size
    for i in range(num_sec):
        name = d[sec:sec+8].rstrip(b'\0').decode('latin1')
        vsize, vaddr, rawsize, rawptr = struct.unpack_from('<IIII', d, sec + 8)
        secs.append((vaddr, max(vsize, rawsize), rawptr))
        sec += 40
    def off(rva):
        for vaddr, size, rawptr in secs:
            if vaddr <= rva < vaddr + size:
                return rawptr + (rva - vaddr)
        return None
    out = []
    p = off(imp_rva)
    while True:
        desc = d[p:p+20]
        if len(desc) < 20 or desc == b'\0'*20:
            break
        name_rva, = struct.unpack_from('<I', desc, 12)
        o = off(name_rva)
        end = d.index(b'\0', o)
        out.append(d[o:end].decode('latin1'))
        p += 20
    return out

for f in sys.argv[1:]:
    print(f)
    for n in imports(f):
        print('   ', n)