"""Verify storage cache, write and flush labs."""
from pathlib import Path
import re, stat
import fs_test

FIXTURES=Path(__file__).resolve().parent/"tests"/"storage"
SECTOR=512

def verify(image, release, target_dir, qemu_monitor, wait_for, *, linker):
    folder=target_dir/"storage"/("release" if release else "debug")
    folder.mkdir(parents=True,exist_ok=True)
    raw=bytes((lba+3*i)&255 for lba in range(64) for i in range(SECTOR))
    base=folder/"data.img"; base.write_bytes(raw)
    config=folder/"fault.conf"
    config.write_text('[inject-error]\nevent = "read_aio"\nerrno = "5"\nsector = "7"\nonce = "on"\nimmediately = "on"\n', encoding="ascii")
    faulted={"driver":"blkdebug","config":str(config),"image":{"driver":"file","filename":str(base)}}
    for name,src,defines,drive in [
      ("cache",FIXTURES/"cache.asm",(),base), ("fault",FIXTURES/"cache.asm",("FAULTED=1",),faulted)]:
      exe=fs_test.link_program(linker,folder,name,src,defines)
      archive=fs_test.write_entries(folder/(name+".cpio"),[("bin",stat.S_IFDIR|0o755,b""),("bin/init",stat.S_IFREG|0o755,exe)])
      run(image(archive),folder,name,drive,qemu_monitor,wait_for)
    exe=fs_test.link_program(linker,folder,"write",FIXTURES/"write.asm")
    archive=fs_test.write_entries(folder/"write.cpio",[("bin",stat.S_IFDIR|0o755,b""),("bin/init",stat.S_IFREG|0o755,exe)])
    run(image(archive),folder,"write",base,qemu_monitor,wait_for,persistent=True)
    after=base.read_bytes()
    if after[4*SECTOR:5*SECTOR] != bytes([0xc4])*SECTOR:
        raise RuntimeError("write did not persist target sector")
    journal=folder/"journal.img"
    data=bytearray(raw)
    for lba, value in ((16,1),(17,1)):
        data[lba*SECTOR:(lba+1)*SECTOR]=value.to_bytes(8,"little")+bytes([lba+value])*(SECTOR-8)
    data[26*SECTOR:27*SECTOR]=bytes(SECTOR)
    journal.write_bytes(data)
    exe=fs_test.link_program(linker,folder,"journal",FIXTURES/"journal.asm",("COMMIT=1","FIRST=2","SECOND=2"))
    archive=fs_test.write_entries(folder/"journal.cpio",[("bin",stat.S_IFDIR|0o755,b""),("bin/init",stat.S_IFREG|0o755,exe)])
    run(image(archive),folder,"journal",journal,qemu_monitor,wait_for,persistent=True)
    persisted=journal.read_bytes()
    if int.from_bytes(persisted[16*SECTOR:16*SECTOR+8],"little") != 2:
        raise RuntimeError("redo commit did not persist generation")
    print("QEMU storage: LRU cache, failed-fill retry, ATA write/flush and redo commit verified")

def run(boot,folder,name,drive,qemu_monitor,wait_for,persistent=False):
    with qemu_monitor(boot,folder/(name+".log"),folder/(name+".stderr.log"),data_drive=drive,persistent_data=persistent) as (_,process,logs):
      def done():
        lines=logs().split("\n")[:-1]
        if any(x.startswith(("fs: error","memory: error","kernel panic:","exception:")) for x in lines):
            raise RuntimeError("\n".join(lines))
        return lines if any(x.startswith("fs: complete ") for x in lines) else None
      lines=wait_for(done,process,"storage "+name)
    event=next((x for x in lines if x.startswith("fs: complete ")),"")
    m=re.fullmatch(r"fs: complete status=(\d+) output=(\S+) pages=(\d+)",event)
    if not m or m.group(1) != "0":
        raise RuntimeError("storage "+name+" failed: "+event)
