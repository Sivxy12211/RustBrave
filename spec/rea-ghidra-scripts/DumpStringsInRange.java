/* ###
 * Dump every defined string-like Data item inside an address range.
 *
 *   analyzeHeadless <proj> <name> -process <prog> -noanalysis \
 *       -postScript DumpStringsInRange.java 0x1938b6000 0x1938b9000
 *
 * Prints: RANGE va=0x<addr> type=<DataType> value=<text>
 */
//@category REA

import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressSet;
import ghidra.program.model.listing.Data;
import ghidra.program.model.listing.DataIterator;

public class DumpStringsInRange extends GhidraScript {

    @Override
    protected void run() throws Exception {
        String[] args = getScriptArgs();
        if (args.length != 2) {
            println("RANGE: expected <startHex> <endHex>");
            return;
        }
        Address start = currentProgram.getAddressFactory().getDefaultAddressSpace()
                .getAddress(args[0]);
        Address end = currentProgram.getAddressFactory().getDefaultAddressSpace()
                .getAddress(args[1]);
        AddressSet set = new AddressSet(start, end);
        long base = start.getOffset();
        int shown = 0;
        DataIterator it = currentProgram.getListing().getDefinedData(set, true);
        while (it.hasNext()) {
            Data d = it.next();
            Object value = d.getValue();
            if (!(value instanceof String)) {
                continue;
            }
            String text = ((String) value).replace("\r", "\\r").replace("\n", "\\n");
            if (text.length() > 220) {
                text = text.substring(0, 220) + "...";
            }
            long delta = d.getAddress().getOffset() - base;
            println(String.format("RANGE +0x%05x va=0x%s type=%s value=%s",
                    delta, d.getAddress(), d.getDataType().getName(), text));
            shown++;
        }
        println("RANGE: shown=" + shown);
    }
}
