// Prints one `minecraft:<block>` name per line (sorted) for every block whose
// `BlockBehaviour.Properties` carry `requiresCorrectToolForDrops()`
// (BlockBehaviour), read
// straight off the registered block states via the same accessor vanilla's
// `Player.hasCorrectToolForDrops` calls
// (Player ->
// `BlockState.requiresCorrectToolForDrops()`, BlockBehaviour).
//
// This is the ground truth for `crates/loot/assets/requires_correct_tool.txt`
// (`mc_loot::requires_correct_tool_for_drops`): the flag lives only in
// `Blocks` registration property chains (direct calls plus everything
// `ofLegacyCopy`/`ofFullCopy` copy, BlockBehaviour, and the
// `registerStair`/`registerSlab`/`registerWall` helpers and
// `WeatheringCopperCollection`/`ColorCollection` families built on them), so
// a text scan of Blocks can drift from what the classes actually
// register. Dumping the live registry cannot.
//
// Compiled and run by `gen_loot.js` (same classpath recipe as `run.sh`):
//   javac -proc:none -nowarn -d <classes> -cp <server jar>:<libraries/**/*.jar> RequiresCorrectToolDump.java
//   java  -cp <same>:<classes> RequiresCorrectToolDump <outFile>
// (The names go to a file, not stdout: `Bootstrap.bootStrap` redirects
// System.out through the log, which would prefix the lines.)
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;

public class RequiresCorrectToolDump {
   public static void main(final String[] args) throws Exception {
      SharedConstants.tryDetectVersion();   // net.minecraft.SharedConstants
      Bootstrap.bootStrap();                // Bootstrap

      List<String> names = new ArrayList<>();
      for (Block block : BuiltInRegistries.BLOCK) {
         BlockState state = block.defaultBlockState();
         if (state.requiresCorrectToolForDrops()) {
            names.add(BuiltInRegistries.BLOCK.getKey(block).toString());
         }
      }
      names.sort(String::compareTo);
      List<String> lines = new ArrayList<>(names.size());
      for (String name : names) {
         lines.add(name);
      }
      Files.write(Path.of(args[0]), lines);
      Bootstrap.realStdoutPrintln("wrote " + names.size() + " tool-required blocks -> " + args[0]);
   }
}
