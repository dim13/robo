// Pre-analysis setup for the boot loader (boot.bin): RAM/IO blocks, the flash routines
// copied to RAM at 0xFFB050, the application entry table at 0x4000 and the vectors.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.data.PointerDataType;
import ghidra.program.model.mem.*;
import ghidra.program.model.symbol.SourceType;

public class BootSetup extends GhidraScript {
	static final long RAMCODE = 0xffb050L, SRC = 0x35e0L, END = 0x3c36L;

	@Override
	public void run() throws Exception {
		Memory m = currentProgram.getMemory();
		byte[] code = new byte[(int) (END - SRC)];
		m.getBytes(toAddr(SRC), code);
		MemoryBlock b = m.createUninitializedBlock("RAM", toAddr(0xff0000), RAMCODE - 0xff0000, false);
		b.setWrite(true);
		b.setVolatile(true);
		b = m.createInitializedBlock("RAMCODE", toAddr(RAMCODE), code.length, (byte) 0, monitor, false);
		m.setBytes(toAddr(RAMCODE), code);
		b.setWrite(true);
		b.setExecute(true);
		b.setComment(String.format("copy of flash 0x%x-0x%x", SRC, END - 1));
		long top = RAMCODE + code.length;
		b = m.createUninitializedBlock("RAM2", toAddr(top), 0x1000000 - top, false);
		b.setWrite(true);
		b.setVolatile(true);
		b = m.createUninitializedBlock("APP", toAddr(0x4000), 0x2c, false);
		for (int i = 0; i < 11; i++)
			createData(toAddr(0x4000 + 4 * i), PointerDataType.dataType);
		for (int i = 0; i < 128; i++) {
			Address va = toAddr(i * 4);
			long t = getInt(va) & 0xffffffffL;
			if (t == 0xffffffffL || t >= 0x4000) continue;
			createData(va, PointerDataType.dataType);
			Address ta = toAddr(t);
			if (getFunctionAt(ta) != null) continue;
			String name = i == 0 ? "reset" : "vec" + i;
			createLabel(ta, name, true, SourceType.USER_DEFINED);
			addEntryPoint(ta);
			disassemble(ta);
			createFunction(ta, name);
		}
	}
}
