import net.minecraft.util.EasingType;

public class EaseDump {
    static Object[] cubic(float x1, float y1, float x2, float y2) {
        return new Object[] { "cubic " + x1 + " " + y1 + " " + x2 + " " + y2, EasingType.cubicBezier(x1, y1, x2, y2) };
    }

    public static void main(String[] args) {
        float[] pts = new float[71];
        int k = 0;
        for (int i = 0; i <= 64; i++) pts[k++] = i / 64f;
        pts[k++] = 0.36363637f;
        pts[k++] = 0.72727275f;
        pts[k++] = 0.9090909f;
        pts[k++] = 0.95454544f;
        pts[k++] = 0.8181818f;
        pts[k++] = 0.54545456f;
        Object[][] table = {
            {"constant", EasingType.CONSTANT}, {"linear", EasingType.LINEAR},
            {"in_back", EasingType.IN_BACK}, {"in_bounce", EasingType.IN_BOUNCE}, {"in_circ", EasingType.IN_CIRC},
            {"in_cubic", EasingType.IN_CUBIC}, {"in_elastic", EasingType.IN_ELASTIC}, {"in_expo", EasingType.IN_EXPO},
            {"in_quad", EasingType.IN_QUAD}, {"in_quart", EasingType.IN_QUART}, {"in_quint", EasingType.IN_QUINT},
            {"in_sine", EasingType.IN_SINE}, {"in_out_back", EasingType.IN_OUT_BACK},
            {"in_out_bounce", EasingType.IN_OUT_BOUNCE}, {"in_out_circ", EasingType.IN_OUT_CIRC},
            {"in_out_cubic", EasingType.IN_OUT_CUBIC}, {"in_out_elastic", EasingType.IN_OUT_ELASTIC},
            {"in_out_expo", EasingType.IN_OUT_EXPO}, {"in_out_quad", EasingType.IN_OUT_QUAD},
            {"in_out_quart", EasingType.IN_OUT_QUART}, {"in_out_quint", EasingType.IN_OUT_QUINT},
            {"in_out_sine", EasingType.IN_OUT_SINE}, {"out_back", EasingType.OUT_BACK},
            {"out_bounce", EasingType.OUT_BOUNCE}, {"out_circ", EasingType.OUT_CIRC},
            {"out_cubic", EasingType.OUT_CUBIC}, {"out_elastic", EasingType.OUT_ELASTIC},
            {"out_expo", EasingType.OUT_EXPO}, {"out_quad", EasingType.OUT_QUAD},
            {"out_quart", EasingType.OUT_QUART}, {"out_quint", EasingType.OUT_QUINT},
            {"out_sine", EasingType.OUT_SINE},
            cubic(0.25f, 0f, 0.75f, 1f),
            cubic(0.362f, 0.241f, 1.0f - 0.362f, 1.0f - 0.241f),
            cubic(0.8f, 0f, 0.2f, 1f),
            cubic(0f, 0f, 1f, 1f),
        };
        StringBuilder sb = new StringBuilder();
        for (Object[] row : table) {
            String name = (String) row[0];
            EasingType e = (EasingType) row[1];
            for (float x : pts) {
                float y = e.apply(x);
                sb.append(name).append('\t')
                  .append(Integer.toHexString(Float.floatToRawIntBits(x))).append('\t')
                  .append(Integer.toHexString(Float.floatToRawIntBits(y))).append('\n');
            }
        }
        System.out.print(sb);
    }
}
