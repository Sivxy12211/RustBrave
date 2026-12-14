/* ###
 * Fast string-only auto-analysis preset for huge PE targets.
 *
 * Disables every registered top-level analyzer except ASCII Strings so that a
 * 343 MB chrome.dll can be analyzed to defined strings in minutes instead of
 * hours (Decompiler Parameter ID / Stack dominate otherwise).
 *
 * Intended as an analyzeHeadless -preScript:
 *   analyzeHeadless <proj> <name> -process <prog> -preScript StringOnlyAnalysis.java
 */
//@category REA

import ghidra.app.script.GhidraScript;
import ghidra.program.model.listing.Program;

import java.util.HashMap;
import java.util.Map;
import java.util.TreeSet;

public class StringOnlyAnalysis extends GhidraScript {

    private static final String KEEP = "ASCII Strings";

    @Override
    protected void run() throws Exception {
        Program program = currentProgram;
        Map<String, String> current = getCurrentAnalysisOptionsAndValues(program);
        println("STRING_ONLY: registered options = " + current.size());

        Map<String, String> updates = new HashMap<>();
        TreeSet<String> disabled = new TreeSet<>();
        for (String name : current.keySet()) {
            if (!name.contains(".")) {          // top-level analyzer toggle
                updates.put(name, "false");
                disabled.add(name);
            }
        }
        disabled.remove(KEEP);
        updates.put(KEEP, "true");

        setAnalysisOptions(program, updates);
        println("STRING_ONLY: disabled = " + String.join(" | ", disabled));
        println("STRING_ONLY: enabled  = " + KEEP);
        println("STRING_ONLY: min length = " + current.get("ASCII Strings.Minimum String Length")
                + ", require null = " + current.get("ASCII Strings.Require Null Termination for String"));
    }
}
