// Shapes text with HarfBuzz and reports how much of its operation budget that took, in total and per lookup.
#define FM_THREAD static thread_local
FM_THREAD int fm_factor = 4096, fm_start, fm_left, fm_child;
FM_THREAD int fm_self[8192], fm_calls[8192];
#define HB_BUFFER_MAX_OPS_FACTOR fm_factor
#include "harfbuzz.cc"

struct fm_glyph { uint32_t glyph, cluster; int32_t x_offset, y_offset, x_advance; };

extern "C" {
hb_font_t *fm_font (const char *data, unsigned size)
{
  hb_blob_t *blob = hb_blob_create (data, size, HB_MEMORY_MODE_DUPLICATE, nullptr, nullptr);
  hb_face_t *face = hb_face_create (blob, 0);
  hb_font_t *font = hb_font_create (face);
  hb_face_destroy (face);
  hb_blob_destroy (blob);
  return font;
}

void fm_font_destroy (hb_font_t *font) { hb_font_destroy (font); }

// `factor` is the budget per character. Returns a buffer to read with fm_glyphs.
hb_buffer_t *fm_shape (hb_font_t *font, const char *text, unsigned size, int factor, int *used)
{
  fm_factor = factor;
  fm_child = 0;
  memset (fm_self, 0, sizeof fm_self);
  memset (fm_calls, 0, sizeof fm_calls);

  hb_buffer_t *buffer = hb_buffer_create ();
  hb_buffer_add_utf8 (buffer, text, size, 0, size);
  hb_buffer_guess_segment_properties (buffer);
  hb_shape (font, buffer, nullptr, 0);
  *used = fm_start - fm_left;
  return buffer;
}

unsigned fm_length (hb_buffer_t *buffer) { return hb_buffer_get_length (buffer); }

void fm_glyphs (hb_buffer_t *buffer, fm_glyph *out)
{
  unsigned count;
  hb_glyph_info_t *info = hb_buffer_get_glyph_infos (buffer, &count);
  hb_glyph_position_t *pos = hb_buffer_get_glyph_positions (buffer, &count);
  for (unsigned i = 0; i < count; i++)
    out[i] = {info[i].codepoint, info[i].cluster, pos[i].x_offset, pos[i].y_offset, pos[i].x_advance};
}

void fm_buffer_destroy (hb_buffer_t *buffer) { hb_buffer_destroy (buffer); }

void fm_costs (int *self_costs, int *calls)
{
  memcpy (self_costs, fm_self, sizeof fm_self);
  memcpy (calls, fm_calls, sizeof fm_calls);
}
}
