#!/usr/bin/env python3
"""Checks and reports for build.sh. No dependencies beyond the Python standard library.

  inspect.py imports <app.pie> <stub.so>...
      The intermediate PIE: its needed libraries, every imported symbol with the module that
      provides it (same rule as the converter: first needed library whose stub exports the
      name), and the relocation types. Fails on a symbol no stub exports, on an exported
      (defined) dynamic symbol and on a relocation type the console loader is not known to take.

  inspect.py eboot <eboot.elf>
      The converted PS5 ELF (as extracted again from the final eboot.bin): header, segments,
      process parameters, imported modules and libraries. Fails if a structural rule of
      docs/spec/ps5-app-native.md section 1.3 is broken.
"""
import struct
import sys

# x86-64 relocation types the PS4/PS5 dynamic loader is known to process.
RELOCATIONS = {1: "R_X86_64_64", 6: "R_X86_64_GLOB_DAT", 7: "R_X86_64_JUMP_SLOT",
               8: "R_X86_64_RELATIVE", 16: "R_X86_64_DTPMOD64"}


def fail(message):
    sys.exit("inspect: " + message)


def cstring(data, offset):
    end = data.index(b"\0", offset)
    return data[offset:end].decode("ascii", "replace")


class Elf:
    """Section-header view of an ordinary ELF64 (PIE or stub)."""

    def __init__(self, path):
        self.path = path
        with open(path, "rb") as stream:
            self.data = data = stream.read()
        if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
            fail("%s is not a little-endian ELF64" % path)
        shoff, = struct.unpack_from("<Q", data, 0x28)
        shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3A)
        raw = [struct.unpack_from("<IIQQQQIIQQ", data, shoff + i * shentsize) for i in range(shnum)]
        names = raw[shstrndx]
        self.sections = [dict(name=cstring(data, names[4] + s[0]), type=s[1], flags=s[2], addr=s[3],
                              offset=s[4], size=s[5], link=s[6], entsize=s[9]) for s in raw]

    def section_data(self, section):
        return self.data[section["offset"]:section["offset"] + section["size"]]

    def dynamic_symbols(self):
        """[(name, section_index, binding)] of .dynsym, entry 0 skipped."""
        for section in self.sections:
            if section["type"] == 11:
                strings = self.sections[section["link"]]
                table = self.section_data(section)
                result = []
                for at in range(24, len(table), 24):
                    name, info, _other, shndx = struct.unpack_from("<IBBH", table, at)
                    result.append((cstring(self.data, strings["offset"] + name), shndx, info >> 4))
                return result
        return []

    def dynamic(self):
        """[(tag, value-or-string)] of .dynamic; DT_NEEDED and DT_SONAME resolved to text."""
        for section in self.sections:
            if section["type"] == 6:
                strings = self.sections[section["link"]]
                table = self.section_data(section)
                result = []
                for at in range(0, len(table), 16):
                    tag, value = struct.unpack_from("<qQ", table, at)
                    if tag == 0:
                        break
                    if tag in (1, 14):
                        value = cstring(self.data, strings["offset"] + value)
                    result.append((tag, value))
                return result
        return []

    def relocation_types(self):
        counts = {}
        for section in self.sections:
            if section["type"] == 4 and section["name"] in (".rela.dyn", ".rela.plt"):
                table = self.section_data(section)
                for at in range(0, len(table), 24):
                    info, = struct.unpack_from("<Q", table, at + 8)
                    counts[info & 0xFFFFFFFF] = counts.get(info & 0xFFFFFFFF, 0) + 1
        return counts


def module_of(soname):
    return soname.replace(".sprx", ".prx").split(".")[0]


def command_imports(pie_path, stub_paths):
    pie = Elf(pie_path)
    stubs = {}
    for path in stub_paths:
        stub = Elf(path)
        soname = [value for tag, value in stub.dynamic() if tag == 14]
        if not soname:
            fail("stub without SONAME: " + path)
        exports = {name for name, shndx, binding in stub.dynamic_symbols() if shndx != 0 and binding in (1, 2)}
        stubs.setdefault(module_of(soname[0]), (path, exports))  # first stub of a module wins

    needed = [module_of(value) for tag, value in pie.dynamic() if tag == 1]
    for module in needed:
        if module not in stubs:
            fail("needed module %s has no stub among the given files" % module)
    by_module = {module: [] for module in needed}
    for name, shndx, _binding in pie.dynamic_symbols():
        if shndx != 0:
            fail("the PIE exports %s; the converter takes imports only" % name)
        provider = next((module for module in needed if name in stubs[module][1]), None)
        if provider is None:
            fail("no needed stub exports %s" % name)
        by_module[provider].append(name)

    print("imported modules (%d) and symbols (%d):" % (len(needed), sum(map(len, by_module.values()))))
    for module in needed:
        names = sorted(by_module[module])
        print("  %-22s %3d  %s" % (module, len(names), " ".join(names)))
        if not names:
            fail("module %s is needed but nothing is imported from it" % module)

    counts = pie.relocation_types()
    print("dynamic relocations: " + ", ".join(
        "%s x%d" % (RELOCATIONS.get(kind, "type %d" % kind), count) for kind, count in sorted(counts.items())))
    unknown = [kind for kind in counts if kind not in RELOCATIONS]
    if unknown:
        fail("relocation types the console loader is not known to accept: %r" % unknown)

    layout = [s for s in pie.sections if s["flags"] & 2]
    print("PIE sections: " + " ".join("%s@0x%x+0x%x" % (s["name"], s["addr"], s["size"]) for s in layout))
    for forbidden in (".tdata", ".tbss", ".init", ".fini", ".ctors", ".dtors"):
        if any(s["name"] == forbidden and s["size"] for s in pie.sections):
            fail("unexpected section %s in the PIE" % forbidden)


def command_eboot(path):
    with open(path, "rb") as stream:
        data = stream.read()
    if data[:4] != b"\x7fELF":
        fail("not an ELF: " + path)
    osabi, abiversion = data[7], data[8]
    e_type, machine = struct.unpack_from("<HH", data, 0x10)
    entry, phoff = struct.unpack_from("<QQ", data, 0x18)
    phentsize, phnum = struct.unpack_from("<HH", data, 0x36)
    print("ELF: type 0x%04x  OS ABI %d  ABI version %d  machine 0x%x  entry 0x%x  %d program headers"
          % (e_type, osabi, abiversion, machine, entry, phnum))
    if (e_type, osabi, abiversion, machine) != (0xFE10, 9, 2, 0x3E):
        fail("header is not a PS5 dynamic executable (want type 0xfe10, OS ABI 9, ABI version 2)")

    names = {1: "LOAD", 2: "DYNAMIC", 4: "NOTE", 7: "TLS", 0x61000001: "SCE_PROCPARAM",
             0x6474E550: "GNU_EH_FRAME", 0x6474E552: "GNU_RELRO", 0x6FFFFF00: "SCE_COMMENT",
             0x6FFFFF01: "SCE_VERSION"}
    headers = []
    for index in range(phnum):
        kind, flags, offset, vaddr, _paddr, filesz, memsz, align = struct.unpack_from(
            "<IIQQQQQQ", data, phoff + index * phentsize)
        headers.append((kind, flags, offset, vaddr, filesz, memsz, align))
        print("  %-14s flags %d  offset 0x%07x  vaddr 0x%07x  filesz 0x%06x  memsz 0x%06x  align 0x%x"
              % (names.get(kind, hex(kind)), flags, offset, vaddr, filesz, memsz, align))
        if kind == 1 and flags and offset % 0x4000 != vaddr % 0x4000:
            fail("a mapped LOAD has incongruent offset and address")
    loads = [h for h in headers if h[0] == 1]
    if [h[1] for h in loads] != [1, 4, 6, 6, 0]:
        fail("LOAD segments are not execute-only, read-only, RELRO, data, flags-zero")
    for kind, _flags, _offset, _vaddr, _filesz, memsz, _align in headers:
        # Firmware 6.02 refuses a non-zero memory size on the comment and on the trailing note.
        if kind == 0x6FFFFF00 and memsz != 0:
            fail("comment record has a memory size")
    if headers[-1][0] != 4 or headers[-1][5] != 0:
        fail("trailing note must be last and have no memory size")
    if not loads[0][3] <= entry < loads[0][3] + loads[0][5]:
        fail("entry point is outside the text segment")

    def file_offset(address):
        for kind, _flags, offset, vaddr, filesz, _memsz, _align in headers:
            if kind == 1 and vaddr <= address < vaddr + filesz:
                return offset + address - vaddr
        fail("address 0x%x is in no LOAD segment" % address)

    param = next(h for h in headers if h[0] == 0x61000001)
    size, magic, unknown, companion_sdk, module_sdk = struct.unpack_from("<Q4sIII", data, param[2])
    print("process parameters: size 0x%x magic %s value %d companion SDK 0x%08x application SDK 0x%08x"
          % (size, magic.decode("ascii", "replace"), unknown, companion_sdk, module_sdk))
    if size != 0x60 or magic != b"ORBI":
        fail("bad process-parameter record")

    dynamic = next(h for h in headers if h[0] == 2)
    entries = []
    for at in range(dynamic[2], dynamic[2] + dynamic[4], 16):
        tag, value = struct.unpack_from("<qQ", data, at)
        if tag == 0:
            break
        entries.append((tag, value))
    table = dict((tag, value) for tag, value in entries if tag not in (1, 0x61000045, 0x61000049, 0x61000019))
    strings = file_offset(table[5])
    modules = [cstring(data, strings + (value & 0xFFFFFFFF)) for tag, value in entries if tag == 0x61000045]
    libraries = [cstring(data, strings + (value & 0xFFFFFFFF)) for tag, value in entries if tag == 0x61000049]
    files = [cstring(data, strings + value) for tag, value in entries if tag == 1]
    symbols = table[0x6100003F] // 24
    print("dynamic: %d symbols (incl. the null entry), %d RELA (%d relative), %d PLT RELA"
          % (symbols, table[8] // 24, table[0x6FFFFFF9], table[2] // 24))
    print("imported modules (%d): %s" % (len(modules), " ".join(modules)))
    print("imported libraries (%d): %s" % (len(libraries), " ".join(libraries)))
    print("needed files: " + " ".join(files))
    if not modules or len(modules) != len(files):
        fail("module list and needed-file list disagree")
    # Every symbol name must be an 11-character NID with library and module suffixes.
    symbol_table = file_offset(table[6])
    for index in range(1, symbols):
        name = cstring(data, strings + struct.unpack_from("<I", data, symbol_table + index * 24)[0])
        parts = name.split("#")
        if len(parts) != 3 or len(parts[0]) != 11:
            fail("symbol %d is not an encoded import: %r" % (index, name))
    print("all %d imports are NID-encoded (name#library#module)" % (symbols - 1))


def main():
    if len(sys.argv) >= 4 and sys.argv[1] == "imports":
        command_imports(sys.argv[2], sys.argv[3:])
    elif len(sys.argv) == 3 and sys.argv[1] == "eboot":
        command_eboot(sys.argv[2])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
