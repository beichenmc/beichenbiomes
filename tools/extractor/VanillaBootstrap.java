// Vanilla registry bootstrap shared by the extractor and the Java decode tap.
// Reproduces the server registry pipeline (WorldLoader plus
// ReloadableServerRegistries, minus recipes and advancements) so every layer matches what a running
// vanilla server holds. Call once per JVM before any registry or codec use.
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.stream.Stream;
import net.minecraft.SharedConstants;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.component.DataComponentInitializers;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.VanillaPackResources;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.CloseableResourceManager;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.server.packs.resources.ResourceManager;
import net.minecraft.tags.TagLoader;
import net.minecraft.util.Util;
import net.minecraft.world.level.storage.loot.LootDataType;

public final class VanillaBootstrap {
   private VanillaBootstrap() {
   }

   public static LayeredRegistryAccess<RegistryLayer> load() {
      SharedConstants.tryDetectVersion();   // net.minecraft.SharedConstants
      Bootstrap.bootStrap();                // Bootstrap

      // --- Reproduce WorldLoader.load's registry pipeline (server/WorldLoader) ---
      // 26.3: createVanillaPackSource() returns VanillaPackResources, which is no longer a
      // PackResources itself — fullResources() is the layer the server data packs are read from
      // (VanillaPackResources, VanillaPackResourcesBuilder.pushJarResources()).
      VanillaPackResources vanillaPack = ServerPacksSource.createVanillaPackSource();
      CloseableResourceManager resources = new MultiPackResourceManager(
         PackType.SERVER_DATA, List.of(vanillaPack.fullResources())
      );
      LayeredRegistryAccess<RegistryLayer> layers = RegistryLayer.createRegistryAccess();
      // STATIC-layer tag files (world loader step 1)
      List<Registry.PendingTags<?>> staticLayerTags = TagLoader.loadTagsForExistingRegistries(resources, layers.getLayer(RegistryLayer.STATIC));
      // WORLD layer (26.3 renamed the old WORLDGEN layer; RegistryLayer)
      RegistryAccess.Frozen worldLoadContext = layers.getAccessForLoading(RegistryLayer.WORLD);
      List<HolderLookup.RegistryLookup<?>> worldContext = TagLoader.buildUpdatedLookups(worldLoadContext, staticLayerTags);
      RegistryAccess.Frozen world = RegistryDataLoader
         .load((ResourceManager) resources, worldContext, RegistryDataLoader.WORLD_REGISTRIES, Util.backgroundExecutor())
         .join();
      // DIMENSIONS layer
      List<HolderLookup.RegistryLookup<?>> dimensionContext = Stream
         .concat(worldContext.stream(), world.listRegistries())
         .toList();
      RegistryAccess.Frozen dimensions = RegistryDataLoader
         .load((ResourceManager) resources, dimensionContext, RegistryDataLoader.DIMENSION_REGISTRIES, Util.backgroundExecutor())
         .join();
      LayeredRegistryAccess<RegistryLayer> full = layers.replaceFrom(RegistryLayer.WORLD, world, dimensions);

      // RELOADABLE layer (ReloadableServerRegistries.reload, minus recipes and advancements).
      // 26.3 loads it through RegistryDataLoader like every other layer, so the typed loot codecs
      // come from RELOADABLE_REGISTRIES instead of LootDataType.codec()
      // (ReloadableServerRegistries, RegistryDataLoader).
      List<HolderLookup.RegistryLookup<?>> reloadContextWithTags = TagLoader.buildUpdatedLookups(
         full.getAccessForLoading(RegistryLayer.RELOADABLE), staticLayerTags
      );
      RegistryAccess.Frozen reloadable = RegistryDataLoader
         .load((ResourceManager) resources, reloadContextWithTags, lootRegistries(), Util.backgroundExecutor())
         .join();
      LayeredRegistryAccess<RegistryLayer> fullLayers = full.replaceFrom(RegistryLayer.RELOADABLE, reloadable);
      // vanilla: lookupWithUpdatedTags = concatenateLookups(contextWithTags, reloadable layer)
      HolderLookup.Provider lookupWithUpdatedTags = HolderLookup.Provider.create(
         Stream.concat(reloadContextWithTags.stream(), fullLayers.getLayer(RegistryLayer.RELOADABLE).listRegistries())
      );
      // Built but applied only after, exactly like updateComponentsAndStaticRegistryTags()
      List<DataComponentInitializers.PendingComponents<?>> pendingComponents = BuiltInRegistries.DATA_COMPONENT_INITIALIZERS
         .build(lookupWithUpdatedTags);
      staticLayerTags.forEach(Registry.PendingTags::apply);
      pendingComponents.forEach(DataComponentInitializers.PendingComponents::apply);
      return fullLayers;
   }

   /**
    * {@code RegistryDataLoader.RELOADABLE_REGISTRIES} restricted to the loot data registries
    * ({@code LootDataType.values()} keys), i.e. RELOADABLE minus ADVANCEMENT and RECIPE. Order is
    * vanilla's, so cross-registry references resolve in the same pass
    * ({@code RegistryDataLoader.load} links them through the shared {@code RegistryInfoLookup}).
    */
   private static List<RegistryDataLoader.RegistryData<?>> lootRegistries() {
      Set<ResourceKey<? extends Registry<?>>> keys = new HashSet<>();
      LootDataType.values().forEach(type -> keys.add(type.registryKey()));
      return RegistryDataLoader.RELOADABLE_REGISTRIES.stream().filter(data -> keys.contains(data.key())).toList();
   }
}
