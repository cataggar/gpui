gpui_renderer_d3d11: Reduce CPU use without a GPU, as in most virtual machines
and Remote Desktop sessions. On a software adapter, a frame now redraws only the
rows that changed and fills large backgrounds without shading them. A frame that
looks the same as the last one is no longer presented. The shaders for text and
quads also do less work per pixel.
