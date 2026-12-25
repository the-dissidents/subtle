<script lang="ts">
  interface Props {
    width: number;
    height: number;
    rgba: Uint8ClampedArray<ArrayBuffer>;
  }

  let { width, height, rgba }: Props = $props();

  let canvas: HTMLCanvasElement | undefined = $state();

  $effect(() => {
    if (!canvas) return;
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext('2d');
    if (ctx) {
      ctx.putImageData(new ImageData(rgba, width, height), 0, 0);
    }
  });
</script>

<canvas bind:this={canvas}></canvas>

<style lang="scss">
canvas {
  display: block;
  max-width: 100%;
  height: auto;
  image-rendering: auto;
}
</style>
