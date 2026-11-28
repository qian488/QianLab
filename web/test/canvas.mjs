export function pixel(canvas, x, y) {
  return canvas.evaluate((node, [column, row]) =>
    Array.from(node.getContext("2d").getImageData(column, row, 1, 1).data), [x, y]);
}

export function frameHash(canvas) {
  const palette = [
    0x000000, 0x0000aa, 0x00aa00, 0x00aaaa, 0xaa0000, 0xaa00aa, 0xaa5500, 0xaaaaaa,
    0x555555, 0x5555ff, 0x55ff55, 0x55ffff, 0xff5555, 0xff55ff, 0xffff55, 0xffffff,
  ];
  return canvas.evaluate((node, colors) => {
    const { data } = node.getContext("2d").getImageData(0, 0, node.width, node.height);
    let hash = 0x811c9dc5;
    for (let index = 0; index < data.length; index += 4) {
      const rgb = (data[index] << 16) | (data[index + 1] << 8) | data[index + 2];
      const color = colors.indexOf(rgb);
      if (color === -1 || data[index + 3] !== 255) {
        throw new Error(`Pixel ${index / 4} is outside the opaque VGA palette`);
      }
      hash = Math.imul(hash ^ color, 0x01000193);
    }
    return (hash >>> 0).toString(16).padStart(8, "0");
  }, palette);
}
