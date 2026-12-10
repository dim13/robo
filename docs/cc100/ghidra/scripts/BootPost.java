// Post-analysis cleanup for the boot loader: 0x35e0..0x3c35 is only the image of the flash
// routines that run from RAM at 0xffb050, so drop the functions found there.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.listing.Function;

public class BootPost extends GhidraScript {
	@Override
	public void run() throws Exception {
		var set = currentProgram.getAddressFactory().getAddressSet(toAddr(0x35e0), toAddr(0x3c35));
		for (Function f : currentProgram.getFunctionManager().getFunctions(set, true))
			removeFunction(f);
		clearListing(set);
		setPlateComment(toAddr(0x35e0), "Image of the flash routines; copied to 0xffb050 by update_main");
	}
}
