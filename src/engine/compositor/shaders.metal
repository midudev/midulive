
#include <metal_stdlib>
using namespace metal;

struct Uniforms {
    float4 rect;   // esquinas en clip space: x0, y0 (arriba-izq), x1, y1 (abajo-der)
    float4 color;  // color sólido (modo 0)
    float4 decode; // y_offset, y_scale, c_scale, opacidad
    float4 region; // parte visible de la textura (recorte): u0, v0, u1, v1
    int4 modes;    // origen (0 color, 1 BGRA, 2 NV12), color origen (bit0 = BT.709, bit1 = Display P3),
                   // plano destino (1 = Y, 2 = CbCr), flags destino (bit0 = 709, bit1 = rango vídeo)
    float4 shape;  // forma en px de destino: ancho, alto, radio de las esquinas, grosor del borde
    float4 quad;   // quad en px de destino: ancho, alto; sombra: desenfoque (px), opacidad
    float4 border; // color del borde (rgb)
    int4 fx;       // x: forma (1) o fundido vertical (2), y: máscara de persona (textura 2), z: capa de sombra; w: hay recorte de UV
};

struct VertexOut {
    float4 position [[position]];
    float2 uv;
    float2 local; // 0..1 dentro del quad
};

vertex VertexOut layer_vertex(uint vid [[vertex_id]], constant Uniforms &u [[buffer(0)]]) {
    const float2 unit[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(1, 0), float2(1, 1), float2(0, 1),
    };
    float2 p = unit[vid];
    VertexOut out;
    out.position = float4(mix(u.rect.x, u.rect.z, p.x), mix(u.rect.y, u.rect.w, p.y), 0.0, 1.0);
    out.uv = mix(u.region.xy, u.region.zw, p);
    out.local = p;
    return out;
}

// Mantiene la muestra dentro del recorte: el filtrado lineal no debe mezclar
// el texel vecino que queda fuera (aparecería como una línea en el borde).
float2 inside(float2 uv, constant Uniforms &u, float2 size) {
    if (!u.fx.w) return uv; // El sampler ClampToEdge ya limita la textura completa.
    float4 region = u.region;
    float2 half_texel = 0.5 / size;
    float2 mid = (region.xy + region.zw) * 0.5;
    float2 lo = min(region.xy + half_texel, mid);
    float2 hi = max(region.zw - half_texel, mid);
    return clamp(uv, lo, hi);
}

// Muestreo nítido para reducciones >1,25× (p. ej. pantalla 4K Retina o cámara 4K → 1080p):
// filtro Lanczos-2 separable de 4×4 taps en espacio de píxel de destino. Sólo
// filtra bien hasta 2×: con más reducción las muestras se saltan texels (moiré
// en el texto fino). Lo que se reduce más llega ya reducido por `box_fragment`
// (ver `Compositor::reduce_strong_downscales`). Para cualquier plano.
float4 sample_filtered(texture2d<float> t, sampler smp, float2 uv, constant Uniforms &u) {
    float2 size = float2(t.get_width(), t.get_height());
    float2 dst_step = (u.region.zw - u.region.xy) / max(u.quad.xy, float2(1.0));
    float2 scale = dst_step * size;
    if (max(scale.x, scale.y) <= 1.25) {
        return t.sample(smp, inside(uv, u, size));
    }
    const float off[4] = { -1.25, -0.4167, 0.4167, 1.25 };
    const float w[4]   = { -0.0704, 0.5704, 0.5704, -0.0704 };
    float4 sum = float4(0.0);
    for (int j = 0; j < 4; j++) {
        float4 row = float4(0.0);
        for (int i = 0; i < 4; i++) {
            float2 p = inside(uv + float2(off[i], off[j]) * dst_step, u, size);
            row += t.sample(smp, p) * w[i];
        }
        sum += row * w[j];
    }
    return sum;
}

float4 sample_bgra(texture2d<float> t, sampler smp, float2 uv, constant Uniforms &u) {
    float4 sum = saturate(sample_filtered(t, smp, uv, u));
    sum.rgb = min(sum.rgb, sum.aaa);
    return sum;
}

float sample_luma(texture2d<float> t, sampler smp, float2 uv, constant Uniforms &u) {
    return saturate(sample_filtered(t, smp, uv, u).r);
}

// Distancia con signo (en px) al rectángulo redondeado centrado: negativa dentro.
float rounded_box(float2 p, float2 half_size, float r) {
    r = clamp(r, 0.0, min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// Máscara de la persona con contraste: lo que Vision ve a medias (fondo que
// asoma, objetos dudosos) desaparece y el borde se afila sin perder el antialias.
float matte(texture2d<float> person, sampler smp, float2 uv) {
    return smoothstep(0.3, 0.7, person.sample(smp, uv).r);
}

float3 srgb_to_linear(float3 c) {
    return select(pow((c + 0.055) / 1.055, 2.4), c / 12.92, c <= 0.04045);
}

float3 linear_to_srgb(float3 c) {
    c = saturate(c);
    return select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
}

// Convierte primarios Display P3 (D65) a sRGB / Rec. 709 en luz lineal.
float3 p3_to_srgb(float3 c) {
    float3 lin = srgb_to_linear(saturate(c));
    float3 out = float3(
         1.2249401 * lin.r - 0.2249401 * lin.g,
        -0.0420569 * lin.r + 1.0420569 * lin.g,
        -0.0196376 * lin.r - 0.0786361 * lin.g + 1.0982737 * lin.b
    );
    return linear_to_srgb(out);
}

float4 to_target(float3 rgb, float alpha, constant Uniforms &u) {
    bool bt709 = (u.modes.w & 1) != 0;
    bool video_range = (u.modes.w & 2) != 0;
    float3 k = bt709 ? float3(0.2126, 0.7152, 0.0722) : float3(0.299, 0.587, 0.114);
    float luma = dot(k, rgb); // premultiplicada
    if (u.modes.z == 1) {
        float value = video_range ? (16.0 / 255.0) * alpha + luma * (219.0 / 255.0) : luma;
        return float4(value, 0.0, 0.0, alpha);
    }
    float cb = (rgb.b - luma) / (bt709 ? 1.8556 : 1.772);
    float cr = (rgb.r - luma) / (bt709 ? 1.5748 : 1.402);
    float scale = video_range ? 224.0 / 255.0 : 1.0;
    float center = video_range ? 128.0 / 255.0 : 0.5;
    return float4(center * alpha + cb * scale, center * alpha + cr * scale, 0.0, alpha);
}

fragment float4 layer_fragment(VertexOut in [[stage_in]],
                               constant Uniforms &u [[buffer(0)]],
                               texture2d<float> tex0 [[texture(0)]],
                               texture2d<float> tex1 [[texture(1)]],
                               texture2d<float> person [[texture(2)]],
                               sampler smp [[sampler(0)]]) {
    float opacity = u.decode.w;

    // Sombra: negro con la forma (o la silueta de la persona) desenfocada.
    if (u.fx.z == 1) {
        float a;
        if (u.fx.y == 1) {
            float2 step = u.quad.z / max(u.quad.xy, float2(1.0)) * (u.region.zw - u.region.xy);
            float sum = 0.0;
            for (int i = -1; i <= 1; i++) {
                for (int j = -1; j <= 1; j++) {
                    sum += matte(person, smp, in.uv + float2(i, j) * step);
                }
            }
            a = sum / 9.0;
        } else {
            float2 p = (in.local - 0.5) * u.quad.xy;
            float d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
            float blur = max(u.quad.z, 0.5);
            a = 1.0 - smoothstep(-blur, blur, d);
        }
        a *= u.quad.w * opacity;
        return to_target(float3(0.0), a, u);
    }

    // Color premultiplicado de la capa.
    float3 rgb;
    float alpha;
    if (u.modes.x == 0) {
        rgb = u.color.rgb * opacity;
        alpha = opacity;
    } else if (u.modes.x == 1) {
        // El texto del chat se desvanece al cruzar el borde de su caja.
        if (u.fx.x == 2) {
            opacity *= smoothstep(0.0, 1.0, (in.local.y - u.shape.x) * u.shape.y);
        }
        float4 c = sample_bgra(tex0, smp, in.uv, u); // ya premultiplicado
        if ((u.modes.y & 2) != 0 && c.a > 0.0001) {
            c.rgb = p3_to_srgb(c.rgb / c.a) * c.a;
        }
        rgb = c.rgb * opacity;
        alpha = c.a * opacity;
    } else {
        float y = (sample_luma(tex0, smp, in.uv, u) - u.decode.x) * u.decode.y;
        float c_center = (u.decode.x > 0.0) ? (128.0 / 255.0) : 0.5;
        // El croma (a media resolución) con el mismo filtro: con su propio
        // tamaño, su reducción es la mitad que la de la luma.
        float2 c = (saturate(sample_filtered(tex1, smp, in.uv, u).rg) - c_center) * u.decode.z;
        float3 v;
        if ((u.modes.y & 1) != 0) {
            v = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
        } else {
            v = float3(y + 1.402 * c.y, y - 0.3441 * c.x - 0.7141 * c.y, y + 1.772 * c.x);
        }
        if ((u.modes.y & 2) != 0) {
            v = p3_to_srgb(v);
        }
        rgb = saturate(v) * opacity;
        alpha = opacity;
    }

    // Quitar el fondo: la máscara de Vision deja sólo a la persona.
    if (u.fx.y == 1) {
        float m = matte(person, smp, in.uv);
        rgb *= m;
        alpha *= m;
    }

    // Máscara redondeada o circular y borde (antialias de 1 px).
    if (u.fx.x == 1) {
        float2 p = (in.local - 0.5) * u.quad.xy;
        float d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
        float outer = saturate(0.5 - d);
        float bw = u.shape.w;
        if (bw > 0.0) {
            float inner = saturate(0.5 - (d + bw));
            float ring = outer - inner;
            rgb = rgb * inner + u.border.rgb * ring * opacity;
            alpha = alpha * inner + ring * opacity;
        } else {
            rgb *= outer;
            alpha *= outer;
        }
    }
    return to_target(rgb, alpha, u);
}

// Reducción previa por bloques: cada texel de salida es la media de un bloque
// de n×n texels de origen (n potencia de 2), con muestras bilineales en la
// esquina de cada 2×2. Triángulo que cubre todo el destino.
struct BoxOut {
    float4 position [[position]];
};

vertex BoxOut box_vertex(uint vid [[vertex_id]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    BoxOut out;
    out.position = float4(p * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

fragment float4 box_fragment(BoxOut in [[stage_in]],
                             constant float4 &params [[buffer(0)]], // n, ancho y alto de salida
                             texture2d<float> src [[texture(0)]],
                             sampler smp [[sampler(0)]]) {
    float2 out_size = params.yz;
    float2 block = 1.0 / out_size;
    float2 origin = floor(in.position.xy) * block;
    int m = max(int(params.x) / 2, 1);
    float4 sum = float4(0.0);
    for (int j = 0; j < m; j++) {
        for (int i = 0; i < m; i++) {
            sum += src.sample(smp, origin + (float2(i, j) + 0.5) / float(m) * block);
        }
    }
    return sum / float(m * m);
}
