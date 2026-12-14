/* ###
 * Dump defined-string matches for a set of keywords from an analyzed program.
 *
 * Runs as a headless post-script against an already-analyzed project:
 *   analyzeHeadless <proj> <name> -process <prog> -noanalysis \
 *       -postScript DumpStringMatches.java doubleclick google-analytics ...
 *
 * Matching: case-insensitive substring against the value of every defined
 * string-like Data item. Output is one line per match:
 *   MATCH pattern=<p> va=0x<addr> value=<text>
 * plus per-pattern totals and a grand total.
 */
//@category REA

import ghidra.app.script.GhidraScript;
import ghidra.program.model.data.DataType;
import ghidra.program.model.listing.Data;
import ghidra.program.model.listing.DataIterator;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

public class DumpStringMatches extends GhidraScript {

    private static final int MAX_VALUE_CHARS = 300;

    @Override
    protected void run() throws Exception {
        String[] args = getScriptArgs();
        if (args.length == 0) {
            println("DUMP_MATCH: no patterns supplied");
            return;
        }
        List<String> patterns = new ArrayList<>();
        for (String a : args) {
            if (a != null && !a.isEmpty()) {
                patterns.add(a.toLowerCase(Locale.ROOT));
            }
        }
        Map<String, Integer> counts = new LinkedHashMap<>();
        for (String p : patterns) {
            counts.put(p, 0);
        }

        int total = 0;
        int scanned = 0;
        DataIterator it = currentProgram.getListing().getDefinedData(true);
        while (it.hasNext()) {
            Data d = it.next();
            scanned++;
            Object value = d.getValue();
            if (!(value instanceof String)) {
                continue;
            }
            String text = (String) value;
            String lower = text.toLowerCase(Locale.ROOT);
            for (String p : patterns) {
                if (lower.contains(p)) {
                    counts.merge(p, 1, Integer::sum);
                    total++;
                    String shown = text.replace("\r", "\\r").replace("\n", "\\n");
                    if (shown.length() > MAX_VALUE_CHARS) {
                        shown = shown.substring(0, MAX_VALUE_CHARS) + "...[truncated]";
                    }
                    DataType dt = d.getDataType();
                    println("MATCH pattern=" + p + " va=0x" + d.getAddress() + " type="
                            + (dt == null ? "?" : dt.getName()) + " value=" + shown);
                }
            }
        }
        println("DUMP_MATCH: scanned_data_items=" + scanned + " total_matches=" + total);
        for (Map.Entry<String, Integer> e : counts.entrySet()) {
            println("DUMP_MATCH: pattern=" + e.getKey() + " count=" + e.getValue());
        }
    }
}
