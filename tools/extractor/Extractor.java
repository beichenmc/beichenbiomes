// Extractor for beichenmc crates/data assets.
// Runs against the unobfuscated vanilla 26.1.2 server jar + its libraries:
//   javac -cp <server jar>;<libraries/**/*.jar> Extractor.java VanillaBootstrap.java
//   java -cp <same>;. Extractor <outDir>
// The registry/tag load pipeline (net.minecraft.server.WorldLoader.load +
// ReloadableServerResources.loadResources, minus commands/recipes/advancements)
// lives in VanillaBootstrap so every dump is byte-faithful to what a running
// vanilla server would hold (the Java decode tap shares that bootstrap).
import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonPrimitive;
import com.mojang.serialization.DynamicOps;
import java.io.IOException;
import java.lang.reflect.Field;
import java.lang.reflect.Modifier;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.stream.Collectors;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderSet;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.core.component.DataComponentMap;
import net.minecraft.core.component.DataComponentPatch;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.NbtOps;
import net.minecraft.nbt.Tag;
import net.minecraft.network.syncher.EntityDataAccessor;
import net.minecraft.network.syncher.EntityDataSerializer;
import net.minecraft.network.syncher.EntityDataSerializers;
import net.minecraft.resources.FileToIdConverter;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.packs.PackResources;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.KnownPack;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.tags.TagKey;
import net.minecraft.util.Util;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.item.Item;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.pathfinder.PathComputationType;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.EntityBlock;
import net.minecraft.world.level.block.SupportType;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.entity.BlockEntityType;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.Property;
import net.minecraft.world.level.material.FlowingFluid;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.PushReaction;
import net.minecraft.world.level.storage.loot.LootDataType;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.shapes.VoxelShape;

public class Extractor {
   private static final Gson GSON = new Gson();

   public static void main(String[] args) throws Exception {
      Path outDir = Path.of(args.length > 0 ? args[0] : "out");
      Files.createDirectories(outDir);

      LayeredRegistryAccess<RegistryLayer> fullLayers = VanillaBootstrap.load();
      // 26.3: createVanillaPackSource() returns VanillaPackResources (not a PackResources);
      // fullResources() carries the location/knownPackInfo (VanillaPackResources).
      PackResources vanillaPack = ServerPacksSource.createVanillaPackSource().fullResources();

      dumpMeta(outDir, vanillaPack);
      dumpBlocks(outDir);
      dumpItems(outDir, fullLayers);
      dumpEntities(outDir);
      dumpEntityData(outDir);
      dumpEntityEvents(outDir);
      dumpSyncedRegistries(outDir, fullLayers);
      dumpTags(outDir, fullLayers);

      Util.shutdownExecutors();
      Bootstrap.realStdoutPrintln("Extractor done -> " + outDir.toAbsolutePath());
   }

   // ---------------------------------------------------------------- meta

   private static void dumpMeta(Path outDir, PackResources vanillaPack) throws IOException {
      JsonObject meta = new JsonObject();
      var version = SharedConstants.getCurrentVersion();
      meta.addProperty("name", version.name());
      meta.addProperty("id", version.id());
      meta.addProperty("world_version", version.dataVersion().version());
      meta.addProperty("series", version.dataVersion().series());
      meta.addProperty("stable", version.stable());
      meta.addProperty("build_time", version.buildTime().toString());
      meta.addProperty("protocol_version", version.protocolVersion());
      JsonObject pack = new JsonObject();
      pack.addProperty("resource", version.packVersion(PackType.CLIENT_RESOURCES).toString());
      pack.addProperty("data", version.packVersion(PackType.SERVER_DATA).toString());
      meta.add("pack_version", pack);
      JsonArray known = new JsonArray();
      vanillaPack.knownPackInfo().ifPresent(kp -> {
         JsonObject o = new JsonObject();
         o.addProperty("namespace", kp.namespace());
         o.addProperty("id", kp.id());
         o.addProperty("version", kp.version());
         known.add(o);
      });
      meta.add("known_packs", known);
      write(outDir.resolve("meta.json"), meta);
   }

   // ---------------------------------------------------------------- blocks

   private record ShapeKey(List<List<Double>> aabbs) {}

   private static void dumpBlocks(Path outDir) throws IOException {
      List<String> extraSoundTypes = new ArrayList<>();

      JsonObject root = new JsonObject();
      JsonArray blocks = new JsonArray();
      JsonArray states = new JsonArray();
      List<ShapeKey> shapes = new ArrayList<>();
      Map<ShapeKey, Integer> shapeIndex = new HashMap<>();

      for (Block block : BuiltInRegistries.BLOCK) {
         JsonObject bj = new JsonObject();
         String name = BuiltInRegistries.BLOCK.getKey(block).toString();
         bj.addProperty("name", name);
         bj.addProperty("id", BuiltInRegistries.BLOCK.getId(block));
         Item asItem = Item.BY_BLOCK.get(block);
         if (asItem != null) bj.addProperty("item", BuiltInRegistries.ITEM.getKey(asItem).toString());
         // per-block physical constants (Block)
         bj.addProperty("friction", block.getFriction());
         bj.addProperty("speed_factor", block.getSpeedFactor());
         bj.addProperty("jump_factor", block.getJumpFactor());
         bj.addProperty("explosion_resistance", block.getExplosionResistance());
         // Block.getBounceRestitution (Block; 26.2): 1.0 slime,
         // 0.75 beds, 0.0 default (Blocks).
         bj.addProperty("bounce_restitution", block.getBounceRestitution());
         // state property keys + possible values, in declaration order (StateHolder.getValues order)
         List<Property<?>> props = new ArrayList<>(block.getStateDefinition().getProperties());
         JsonArray pks = new JsonArray();
         JsonArray pvs = new JsonArray();
         for (Property<?> p : props) {
            pks.add(p.getName());
            JsonArray vals = new JsonArray();
            for (Comparable<?> v : p.getPossibleValues()) vals.add(propertyName(p, v));
            pvs.add(vals);
         }
         bj.add("property_keys", pks);
         bj.add("property_values", pvs);
         int[] stateIds = block.getStateDefinition().getPossibleStates().stream().mapToInt(Block::getId).sorted().toArray();
         bj.addProperty("state_min", stateIds[0]);
         bj.addProperty("state_max", stateIds[stateIds.length - 1]);
         bj.addProperty("default_state", Block.getId(block.defaultBlockState()));
         bj.addProperty("class", block.getClass().getName());
         bj.addProperty("has_block_entity", block instanceof EntityBlock);
         if (block instanceof EntityBlock eb) {
            BlockEntity be = eb.newBlockEntity(BlockPos.ZERO, block.defaultBlockState());
            if (be != null) {
               Identifier beType = BuiltInRegistries.BLOCK_ENTITY_TYPE.getKey(be.getType());
               if (beType != null) bj.addProperty("block_entity_type", beType.toString());
            }
         }
         blocks.add(bj);
      }

      // States are positional arrays (compact); root "state_fields" documents the column order.
      // Column 0 = property values array; fluid column is either the string "minecraft:empty"
      // or [type, amount, source, falling, fluid_random_tick, water].
      String[] stateFields = {
         "props", "destroy_speed", "explosion_resistance", "light", "light_damp", "sky_down",
         "occludes", "solid", "solid_render", "light_shape", "blocks_motion", "random_tick",
         "air", "replaceable", "liquid", "ignited_lava", "terrain_particles", "push",
         "instrument", "map_color", "map_color_id", "emissive", "redstone_conductor",
         "suffocating", "view_blocking", "offset", "sturdy", "sturdy_center", "sturdy_rigid", "full_collision",
         "collision_faces",
         "pf_land", "pf_water", "sound",
         "fluid", "shape", "collision", "occlusion"
      };
      JsonArray fieldsJson = new JsonArray();
      for (String f : stateFields) fieldsJson.add(f);
      root.add("state_fields", fieldsJson);
      // per-state rows ordered by global palette id
      for (int id = 0; id < Block.BLOCK_STATE_REGISTRY.size(); id++) {
         BlockState state = Block.BLOCK_STATE_REGISTRY.byId(id);
         JsonArray sj = new JsonArray();
         // property values (aligned with block.property_keys)
         JsonArray pvals = new JsonArray();
         for (Property<?> p : state.getBlock().getStateDefinition().getProperties()) {
            pvals.add(propertyName(p, state.getValue((Property) p)));
         }
         sj.add(pvals); // props
         sj.add(state.getDestroySpeed(EmptyBlockGetter.INSTANCE, BlockPos.ZERO));
         sj.add(state.getBlock().getExplosionResistance());
         sj.add(state.getLightEmission()); // light
         sj.add(state.getLightDampening()); // light_damp
         sj.add(state.propagatesSkylightDown()); // sky_down
         sj.add(state.canOcclude()); // occludes
         sj.add(state.isSolid()); // solid
         sj.add(state.isSolidRender()); // solid_render
         sj.add(state.useShapeForLightOcclusion()); // light_shape
         // 26.3 deleted `BlockStateBase.blocksMotion()`; the column is now the
         // `minecraft:blocks_motion` block tag (Heightmap, VanillaBlockTagsProvider:
         // BLOCKS_MOTION = BLOCKS_MOTION_NO_LEAVES + LEAVES, and every former `blocksMotion()` caller asks a
         // tag instead — LivingEntity ENTITIES_CAN_TELEPORT_TO, FlowingFluid
         // BLOCKS_FLUID_FLOW, IceBlock ICE_MELTS_WHEN_DESTROYED_ABOVE, all of which are
         // BLOCKS_MOTION sub-tags, VanillaBlockTagsProvider). Reading the tag keeps the
         // column meaning "vanilla motion-blocking".
         sj.add(state.is(net.minecraft.tags.BlockTags.BLOCKS_MOTION)); // blocks_motion
         sj.add(state.isRandomlyTicking()); // random_tick
         sj.add(state.isAir()); // air
         sj.add(state.canBeReplaced()); // replaceable
         sj.add(state.liquid()); // liquid
         sj.add(state.ignitedByLava()); // ignited_lava
         sj.add(state.shouldSpawnTerrainParticles()); // terrain_particles
         sj.add(state.getPistonPushReaction().ordinal()); // push
         sj.add(state.instrument().getSerializedName()); // instrument
         sj.add(state.getMapColor(EmptyBlockGetter.INSTANCE, BlockPos.ZERO).col); // map_color
         sj.add(state.getMapColor(EmptyBlockGetter.INSTANCE, BlockPos.ZERO).id); // map_color_id
         sj.add(state.emissiveRendering()); // emissive (26.2: no level/pos args)
         sj.add(state.isRedstoneConductor(EmptyBlockGetter.INSTANCE, BlockPos.ZERO)); // redstone_conductor
         sj.add(state.isSuffocating(EmptyBlockGetter.INSTANCE, BlockPos.ZERO)); // suffocating
         // 26.3: `isViewBlocking(BlockGetter, BlockPos, AABB)` takes the camera near-plane box
         // (BlockBehaviour); the property default is
         // `(state, level, pos, box) -> this.isSuffocating.test(state, level, pos)` where
         // isSuffocating is `state.is(BlockTags.CAUSES_SUFFOCATION) && isCollisionShapeFullBlock`
         // (BlockBehaviour). Blocks that override it (stairs/slabs/copper
         // NEAR_PLANE_INTERSECTS_OUTLINE, Blocks) cannot be reproduced without a camera
         // box, so read the suffocation tag, the only default predicate vanilla 26.3 still ships.
         sj.add(state.is(net.minecraft.tags.BlockTags.CAUSES_SUFFOCATION) // view_blocking
            && state.isCollisionShapeFullBlock(EmptyBlockGetter.INSTANCE, BlockPos.ZERO));
         sj.add(state.hasOffsetFunction()); // offset
         // sturdy faces: bit i = Direction.values()[i] (down,up,north,south,west,east) for SupportType.FULL
         int sturdy = 0;
         for (Direction d : Direction.values()) {
            if (state.isFaceSturdy(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, d, SupportType.FULL)) sturdy |= 1 << d.ordinal();
         }
         sj.add(sturdy); // sturdy
         // sturdy_center: same bit layout for SupportType.CENTER (`SupportType`);
         // `Block.canSupportCenter` (`Block`) reads the DOWN bit.
         int sturdyCenter = 0;
         for (Direction d : Direction.values()) {
            if (state.isFaceSturdy(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, d, SupportType.CENTER)) sturdyCenter |= 1 << d.ordinal();
         }
         sj.add(sturdyCenter); // sturdy_center
         // sturdy_rigid: same layout for SupportType.RIGID (`SupportType`, the support shape minus the 12x12
         // centre column). `LeavesBlock.getBlockSupportShape` is empty (`LeavesBlock`), so no face of a leaves block
         // is RIGID-sturdy; reading the state here keeps every block override exact.
         int sturdyRigid = 0;
         for (Direction d : Direction.values()) {
            if (state.isFaceSturdy(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, d, SupportType.RIGID)) sturdyRigid |= 1 << d.ordinal();
         }
         sj.add(sturdyRigid); // sturdy_rigid
         sj.add(state.isCollisionShapeFullBlock(EmptyBlockGetter.INSTANCE, BlockPos.ZERO)); // full_collision
         // collision_faces: bit i = Direction.values()[i] (down,up,north,south,west,east), set when
         // `getCollisionShape(..).getFaceShape(d)` is not empty — the face support
         // `SeaPickleBlock.mayPlaceOn` reads (`SeaPickleBlock`, weaker than FULL sturdy).
         int collisionFaces = 0;
         for (Direction d : Direction.values()) {
            if (!state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO).getFaceShape(d).isEmpty())
               collisionFaces |= 1 << d.ordinal();
         }
         sj.add(collisionFaces); // collision_faces
         // `isPathfindable` per `PathComputationType` (`BlockBehaviour` plus the block
         // overrides): this is what the AI pathfinder asks, so it must come from the state, not a
         // hand-written list of block classes.
         sj.add(state.isPathfindable(PathComputationType.LAND)); // pf_land
         sj.add(state.isPathfindable(PathComputationType.WATER)); // pf_water
         // sound set (26.4: data-driven `block_sound_set` registry replaces `SoundType`)
         String stName = state.getSounds()
            .map(key -> key.identifier().getPath())
            .orElse("empty");
         sj.add(stName); // sound
         // fluid: string when empty, else [type, amount, source, falling, random_tick, water]
         FluidState fs = state.getFluidState();
         if (fs.isEmpty()) {
            sj.add("minecraft:empty");
         } else {
            JsonArray fj = new JsonArray();
            fj.add(BuiltInRegistries.FLUID.getKey(fs.getType()).toString());
            fj.add(fs.getAmount());
            fj.add(fs.isSource());
            fj.add(fs.isFalling());
            fj.add(fs.isRandomlyTicking());
            fj.add(fs.is(net.minecraft.tags.FluidTags.WATER));
            sj.add(fj);
         }
         // shapes (deduplicated by value)
         sj.add(dedupe(shapes, shapeIndex, state.getShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, net.minecraft.world.phys.shapes.CollisionContext.empty()))); // shape
         sj.add(dedupe(shapes, shapeIndex, state.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, net.minecraft.world.phys.shapes.CollisionContext.empty()))); // collision
         sj.add(dedupe(shapes, shapeIndex, state.getOcclusionShape())); // occlusion
         states.add(sj);
      }

      JsonArray shapeArr = new JsonArray();
      for (ShapeKey sk : shapes) {
         JsonArray boxes = new JsonArray();
         for (List<Double> aabb : sk.aabbs()) {
            JsonArray box = new JsonArray();
            for (double v : aabb) box.add(v);
            boxes.add(box);
         }
         shapeArr.add(boxes);
      }
      root.add("shapes", shapeArr);
      root.add("blocks", blocks);
      root.add("states", states);
      if (!extraSoundTypes.isEmpty()) {
         Bootstrap.realStdoutPrintln("WARNING: unnamed SoundTypes: " + extraSoundTypes);
      }
      write(outDir.resolve("blocks.json"), root);
   }

   private static <T extends Comparable<T>> String propertyName(Property<?> p, Comparable<?> v) {
      return ((Property<T>) p).getName((T) v);
   }

   private static int dedupe(List<ShapeKey> shapes, Map<ShapeKey, Integer> index, VoxelShape shape) {
      List<List<Double>> boxes = new ArrayList<>();
      for (AABB aabb : shape.toAabbs()) {
         boxes.add(List.of(aabb.minX, aabb.minY, aabb.minZ, aabb.maxX, aabb.maxY, aabb.maxZ));
      }
      ShapeKey key = new ShapeKey(boxes);
      Integer existing = index.get(key);
      if (existing != null) return existing;
      int id = shapes.size();
      shapes.add(key);
      index.put(key, id);
      return id;
   }

   // ---------------------------------------------------------------- items

   private static void dumpItems(Path outDir, LayeredRegistryAccess<RegistryLayer> layers) throws IOException {
      // encode with the composite access over real registries (holders must serialize
      // against their owning registry; tag-patched delegate lookups fail canSerializeIn)
      DynamicOps<Tag> nbtOps = layers.compositeAccess().createSerializationContext(NbtOps.INSTANCE);
      JsonArray items = new JsonArray();
      for (Item item : BuiltInRegistries.ITEM) {
         JsonObject ij = new JsonObject();
         ij.addProperty("id", BuiltInRegistries.ITEM.getId(item));
         ij.addProperty("name", BuiltInRegistries.ITEM.getKey(item).toString());
         ij.addProperty("class", item.getClass().getName());
         ij.addProperty("max_stack_size", item.getDefaultMaxStackSize());
         DataComponentMap components = item.components();
         if (!components.isEmpty()) {
            // same encoding as data generator's RegistryComponentsReport (info/RegistryComponentsReport)
            DataComponentPatch patch = DataComponentPatch.builder().set(components).build();
            Tag tag = DataComponentPatch.CODEC.encodeStart(nbtOps, patch)
               .getOrThrow(err -> new IllegalStateException("components for " + item + ": " + err));
            ij.addProperty("components", tag.toString());
         }
         items.add(ij);
      }
      JsonObject root = new JsonObject();
      root.add("items", items);
      write(outDir.resolve("items.json"), root);
   }

   // ---------------------------------------------------------------- entities

   private static void dumpEntities(Path outDir) throws IOException {
      JsonArray entities = new JsonArray();
      for (net.minecraft.world.entity.EntityType<?> type : BuiltInRegistries.ENTITY_TYPE) {
         JsonObject ej = new JsonObject();
         ej.addProperty("id", BuiltInRegistries.ENTITY_TYPE.getId(type));
         ej.addProperty("name", BuiltInRegistries.ENTITY_TYPE.getKey(type).toString());
         ej.addProperty("width", type.getDimensions().width());
         ej.addProperty("height", type.getDimensions().height());
         ej.addProperty("eye_height", type.getDimensions().eyeHeight());
         ej.addProperty("category", type.getCategory().name().toLowerCase(java.util.Locale.ROOT));
         ej.addProperty("client_tracking_range", type.clientTrackingRange());
         ej.addProperty("update_interval", type.updateInterval());
         ej.addProperty("can_summon", type.canSummon());
         ej.addProperty("can_serialize", type.canSerialize());
         ej.addProperty("fire_immune", type.fireImmune());
         ej.addProperty("can_spawn_far_from_player", type.canSpawnFarFromPlayer());
         ej.addProperty("peaceful", type.isAllowedInPeaceful());
         ej.addProperty("track_deltas", type.trackDeltas());
         ej.addProperty("vanilla_features", type.requiredFeatures().isSubsetOf(FeatureFlags.VANILLA_SET));
         type.getDefaultLootTable().ifPresent(t -> ej.addProperty("loot_table", t.identifier().toString()));
         entities.add(ej);
      }
      JsonObject root = new JsonObject();
      root.add("entities", entities);
      write(outDir.resolve("entities.json"), root);
   }

   // ------------------------------------------------------- entity metadata

   /** `EntityType.factory` (`EntityType`). */
   private static final java.lang.reflect.Field FACTORY_FIELD = findFactoryField();

   private static java.lang.reflect.Field findFactoryField() {
      for (Field f : EntityType.class.getDeclaredFields()) {
         if (EntityType.EntityFactory.class.isAssignableFrom(f.getType())) {
            f.setAccessible(true);
            return f;
         }
      }
      throw new IllegalStateException("EntityType.EntityFactory field not found");
   }

   /**
    * entity_data.json — the synched-entity-data layout every entity type ships
    * to clients:
    * <ul>
    * <li>{@code serializers}: {@code EntityDataSerializers} constant name ->
    * wire id (registration order, EntityDataSerializers);</li>
    * <li>{@code types}: registry path -> the entity class chain (root to
    * leaf);</li>
    * <li>{@code accessors}: per class (deduped) every {@code static final
    * EntityDataAccessor} field with {@code accessor.id()} (the
    * {@code ClassTreeIdRegistry} allocation, SynchedEntityData.defineId) and
    * its serialized wire id.</li>
    * </ul>
    */
   private static void dumpEntityData(Path outDir) throws Exception {
      JsonObject root = new JsonObject();

      JsonObject serializers = new JsonObject();
      for (Map.Entry<String, Integer> e : serializerWireIds().entrySet()) {
         serializers.addProperty(e.getKey(), e.getValue());
      }
      root.add("serializers", serializers);

      JsonObject types = new JsonObject();
      Map<String, JsonArray> accessorsByClass = new TreeMap<>();
      for (EntityType<?> type : BuiltInRegistries.ENTITY_TYPE) {
         Class<?> leaf = entityClassOf(type);
         List<Class<?>> chain = new ArrayList<>();
         for (Class<?> c = leaf; c != null && c != Object.class; c = c.getSuperclass()) {
            chain.add(0, c);
         }
         JsonArray chainJson = new JsonArray();
         for (Class<?> c : chain) {
            chainJson.add(c.getName());
            accessorsByClass.computeIfAbsent(c.getName(), k -> collectAccessors(c));
         }
         types.add(BuiltInRegistries.ENTITY_TYPE.getKey(type).getPath(), chainJson);
      }
      root.add("types", types);
      JsonObject accessors = new JsonObject();
      accessorsByClass.forEach(accessors::add);
      root.add("accessors", accessors);
      write(outDir.resolve("entity_data.json"), root);
   }

   /** {@code EntityDataSerializers} constant name -> wire id, sorted by name. */
   private static Map<String, Integer> serializerWireIds() throws IllegalAccessException {
      Map<String, Integer> out = new TreeMap<>();
      for (Field f : EntityDataSerializers.class.getDeclaredFields()) {
         if (Modifier.isStatic(f.getModifiers()) && EntityDataSerializer.class.isAssignableFrom(f.getType())) {
            EntityDataSerializer<?> ser = (EntityDataSerializer<?>) f.get(null);
            if (ser != null) out.put(f.getName(), EntityDataSerializers.getSerializedId(ser));
         }
      }
      return out;
   }

   /** The {@code static final EntityDataAccessor} fields of one class, by id. */
   private static JsonArray collectAccessors(Class<?> cls) {
      List<Field> fields = new ArrayList<>();
      for (Field f : cls.getDeclaredFields()) {
         if (Modifier.isStatic(f.getModifiers()) && Modifier.isFinal(f.getModifiers())
            && f.getType() == EntityDataAccessor.class) {
            fields.add(f);
         }
      }
      fields.sort(Comparator.comparingInt(f -> accessor(f).id()));
      JsonArray out = new JsonArray();
      for (Field f : fields) {
         EntityDataAccessor<?> acc = accessor(f);
         JsonObject o = new JsonObject();
         o.addProperty("class", cls.getName());
         o.addProperty("field", f.getName());
         o.addProperty("id", acc.id());
         o.addProperty("serializer", EntityDataSerializers.getSerializedId(acc.serializer()));
         out.add(o);
      }
      return out;
   }

   private static EntityDataAccessor<?> accessor(Field f) {
      try {
         f.setAccessible(true);
         return (EntityDataAccessor<?>) f.get(null);
      } catch (IllegalAccessException e) {
         throw new IllegalStateException(f.toString(), e);
      }
   }

   /**
    * The entity class of a registry entry. Primary source is the factory's
    * runtime class (constructors may refuse a null Level — then the exact
    * {@code EntityType<X>} generic signature javac emitted on the constant
    * is used). `Builder.createNothing` types (e.g. player) never construct,
    * so both paths are needed.
    */
   private static Class<?> entityClassOf(EntityType<?> type) {
      Class<?> runtime = null;
      try {
         Entity e = ((EntityType.EntityFactory) FACTORY_FIELD.get(type)).create(type, null);
         if (e != null) runtime = e.getClass();
      } catch (Throwable ignored) {
      }
      Class<?> declared = declaredEntityClass(type);
      if (runtime != null && declared != null && runtime != declared) {
         Bootstrap.realStdoutPrintln(
            "WARNING: " + BuiltInRegistries.ENTITY_TYPE.getKey(type) + " constant is EntityType<" + declared.getName()
               + "> but its factory builds " + runtime.getName() + " — using the factory class"
         );
      }
      if (runtime != null) return runtime;
      if (declared != null) return declared;
      throw new IllegalStateException("cannot resolve entity class for " + BuiltInRegistries.ENTITY_TYPE.getKey(type));
   }

   /**
    * Classes holding the {@code static final EntityType<X>} constants:
    * {@code EntityType} through 26.1.2, the split-off {@code EntityTypes}
    * from 26.2. Looked up by name so the extractor still compiles against a
    * pre-split tree.
    */
   private static List<Class<?>> entityTypeConstantClasses() {
      List<Class<?>> out = new ArrayList<>();
      out.add(EntityType.class);
      try {
         out.add(Class.forName("net.minecraft.world.entity.EntityTypes"));
      } catch (ClassNotFoundException ignored) {
         // pre-26.2 tree — the constants still live on EntityType.
      }
      return out;
   }

   private static Class<?> declaredEntityClass(EntityType<?> type) {
      for (Class<?> holder : entityTypeConstantClasses()) {
         for (Field f : holder.getDeclaredFields()) {
            if (!Modifier.isStatic(f.getModifiers()) || !EntityType.class.isAssignableFrom(f.getType())) continue;
            try {
               if (f.get(null) == type) {
                  java.lang.reflect.Type gt = f.getGenericType();
                  if (gt instanceof java.lang.reflect.ParameterizedType pt
                     && pt.getActualTypeArguments().length == 1) {
                     return classOf(pt.getActualTypeArguments()[0]);
                  }
               }
            } catch (IllegalAccessException ignored) {
            }
         }
      }
      return null;
   }

   private static Class<?> classOf(java.lang.reflect.Type t) {
      if (t instanceof Class<?> c) return c;
      if (t instanceof java.lang.reflect.ParameterizedType pt) return classOf(pt.getRawType());
      if (t instanceof java.lang.reflect.WildcardType wt && wt.getUpperBounds().length > 0) {
         return classOf(wt.getUpperBounds()[0]);
      }
      return null;
   }

   /**
    * entity_events.json — the {@code static final byte} constants of
    * {@code net.minecraft.world.entity.EntityEvent} (name -> event id).
    * Empty when the class is absent on a future version; the Rust side keeps
    * its literals then.
    */
   private static void dumpEntityEvents(Path outDir) throws Exception {
      JsonObject root = new JsonObject();
      try {
         Class<?> cls = Class.forName("net.minecraft.world.entity.EntityEvent");
         List<Field> fields = new ArrayList<>();
         for (Field f : cls.getDeclaredFields()) {
            if (Modifier.isStatic(f.getModifiers()) && Modifier.isFinal(f.getModifiers()) && f.getType() == byte.class) {
               fields.add(f);
            }
         }
         fields.sort(Comparator.comparingInt(f -> {
            try {
               f.setAccessible(true);
               return (int) f.getByte(null);
            } catch (IllegalAccessException e) {
               throw new IllegalStateException(f.toString(), e);
            }
         }));
         for (Field f : fields) {
            f.setAccessible(true);
            root.addProperty(f.getName(), (int) f.getByte(null));
         }
      } catch (ClassNotFoundException e) {
         Bootstrap.realStdoutPrintln("WARNING: net.minecraft.world.entity.EntityEvent absent — entity_events.json empty");
      }
      write(outDir.resolve("entity_events.json"), root);
   }

   // ---------------------------------------------------------------- synced registries

   private static void dumpSyncedRegistries(Path outDir, LayeredRegistryAccess<RegistryLayer> layers) throws IOException {
      // identical to SynchronizeRegistriesTask.sendRegistries (server/network/config/SynchronizeRegistriesTask)
      // with no negotiated known packs -> every entry carries its encoded NBT payload.
      DynamicOps<Tag> ops = layers.compositeAccess().createSerializationContext(NbtOps.INSTANCE);
      // 26.3: RegistryLayer.WORLDGEN is now RegistryLayer.WORLD (RegistryLayer);
      // RegistrySynchronization.networkedRegistries reads the same layer (RegistrySynchronization).
      RegistryAccess registries = layers.getAccessFrom(RegistryLayer.WORLD);
      JsonObject root = new JsonObject();
      List<JsonObject> serialized = new ArrayList<>();
      RegistrySynchronization.packRegistries(ops, registries, java.util.Set.of(), (key, entries) -> {
         JsonObject rj = new JsonObject();
         rj.addProperty("name", key.identifier().toString());
         JsonArray arr = new JsonArray();
         for (RegistrySynchronization.PackedRegistryEntry e : entries) {
            JsonObject ej = new JsonObject();
            ej.addProperty("name", e.id().toString());
            ej.addProperty("data", e.data().map(Tag::toString).orElse(""));
            arr.add(ej);
         }
         rj.add("entries", arr);
         serialized.add(rj);
      });
      JsonArray regs = new JsonArray();
      serialized.forEach(regs::add);
      root.add("registries", regs);
      write(outDir.resolve("synced_registries.json"), root);
   }

   // ---------------------------------------------------------------- tags (Update Tags packet payload)

   private static void dumpTags(Path outDir, LayeredRegistryAccess<RegistryLayer> layers) throws IOException {
      // Same registry set as TagNetworkSerialization.serializeTagsToNetwork (tags/TagNetworkSerialization).
      // Registry streams iterate Map.copyOf results (RegistryAccess),
      // whose order is randomized per JVM run, so both registry and tag names
      // are sorted for determinism.
      Map<String, JsonObject> roots = new TreeMap<>();
      RegistrySynchronization.networkSafeRegistries(layers).forEach(entry -> {
         Registry<Object> registry = (Registry<Object>) entry.value();
         // network order of entries within a tag = bound holder order
         Map<String, JsonArray> tags = new TreeMap<>();
         registry.getTags().forEach(tag -> {
            JsonArray ids = new JsonArray();
            for (Holder<Object> holder : (HolderSet.Named<Object>) tag) {
               ids.add(registry.getId(holder.value()));
            }
            tags.put(tag.key().location().toString(), ids);
         });
         if (!tags.isEmpty()) {
            JsonObject rj = new JsonObject();
            tags.forEach(rj::add);
            roots.put(registry.key().identifier().toString(), rj);
         }
      });
      JsonObject root = new JsonObject();
      roots.forEach(root::add);
      write(outDir.resolve("tags.json"), root);
   }

   private static void write(Path path, JsonElement json) throws IOException {
      Files.writeString(path, GSON.toJson(json));
      Bootstrap.realStdoutPrintln("wrote " + path);
   }
}
